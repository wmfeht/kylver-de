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
    process::{Child, Command},
    sync::Arc,
};

use anyhow::Context;
use kylver_core::{Action, WindowId};
use kylver_gpu::PanelId;
use kylver_protocol::{
    ipc::{CaptureEventPayload, PanelSummary},
    shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingReader},
    wayland::{
        server::{
            kylver_shell_manager_v1::{
                self, Edge, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
            },
            kylver_shell_panel_v1::{self, KylverShellPanelV1},
        },
        unpack_u64,
    },
};
use rustix::fs::{MemfdFlags, memfd_create};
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

use crate::state::{ClientState, KylverState};

/// Maximum byte length accepted for a `kylver_shell_manager_v1.shell_reply_fd` payload (4 MiB).
const MAX_SHELL_REPLY_BYTES: usize = 4 * 1024 * 1024;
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

fn read_shell_reply_memfd(memfd: OwnedFd, byte_size: u32) -> anyhow::Result<String> {
    let size = usize::try_from(byte_size).context("shell_reply_fd byte_size overflows usize")?;
    if size > MAX_SHELL_REPLY_BYTES {
        anyhow::bail!(
            "shell_reply_fd payload size {size} exceeds cap {MAX_SHELL_REPLY_BYTES} bytes"
        );
    }
    let file = File::from(memfd);
    let mut buf = vec![0_u8; size];
    if size > 0 {
        file.read_exact_at(&mut buf, 0)
            .context("failed to read shell_reply_fd memfd bytes")?;
    }
    String::from_utf8(buf).context("shell_reply_fd payload is not valid UTF-8")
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
        }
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

    /// Returns the topmost visible panel requesting [`KeyboardInteractivity::Exclusive`], if any.
    #[must_use]
    pub fn exclusive_keyboard_surface(&self) -> Option<WlSurface> {
        self.panels
            .values()
            .filter(|panel| {
                panel.visible && panel.keyboard_interactivity == KeyboardInteractivity::Exclusive
            })
            .max_by_key(|panel| (panel_layer_rank(panel.layer), panel.id))
            .map(|panel| panel.surface.clone())
    }

    /// Returns visible panels ordered front-to-back (highest [`PanelLayer`] first, then newest
    /// [`PanelId`] first).
    #[must_use]
    pub fn visible_panels_front_to_back(&self) -> Vec<&ShellPanelRecord> {
        let mut list: Vec<&ShellPanelRecord> =
            self.panels.values().filter(|panel| panel.visible).collect();
        list.sort_by_key(|panel| (panel_layer_rank(panel.layer), panel.id));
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

    /// Sends updated `configure(width, height, scale_120, output_name)` events to all registered
    /// panels (e.g. after output resize).
    pub fn configure_all_panels(&self, width: u32, height: u32, scale_120: u32, output_name: &str) {
        for panel in self.panels.values() {
            if panel.resource.is_alive() {
                let name = panel
                    .output_name
                    .as_deref()
                    .unwrap_or(output_name)
                    .to_owned();
                panel.resource.configure(width, height, scale_120, name);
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

    fn remove_panels_for_client(&mut self, client_id: &ClientId) -> Vec<PanelId> {
        let stale: Vec<PanelId> = self
            .panels
            .iter()
            .filter_map(|(&id, panel)| (&panel.client_id == client_id).then_some(id))
            .collect();
        for &id in &stale {
            self.panels.remove(&id);
            self.removed_panel_ids.push(id);
        }
        stale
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
        self.completed_replies.push(ShellCommandReply {
            seq,
            ok,
            json_payload,
        });
    }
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
    spawn_trusted_shell_with_args(display_handle, binary_hint, &[], socket_name)
}

/// Spawns the trusted out-of-process `kylver-shell` binary with explicit CLI arguments,
/// connected via a pre-authenticated `UnixStream::pair()` (`WAYLAND_SOCKET`) with
/// `ClientState::is_trusted_shell = true`.
///
/// # Errors
/// Returns an error if creating the socket pair, clearing `FD_CLOEXEC`, spawning `kylver-shell`,
/// or inserting the trusted client into `display_handle` fails.
pub fn spawn_trusted_shell_with_args(
    display_handle: &DisplayHandle,
    binary_hint: Option<&Path>,
    args: &[&str],
    socket_name: &str,
) -> anyhow::Result<(Client, Child)> {
    let binary = resolve_shell_binary(binary_hint);
    let (parent, child_stream) =
        UnixStream::pair().context("failed to create UnixStream pair for kylver-shell")?;

    fcntl_setfd(&child_stream, FdFlags::empty())
        .context("failed to clear FD_CLOEXEC on kylver-shell WAYLAND_SOCKET")?;
    let child_fd = child_stream.as_raw_fd();

    let xcursor_size = crate::cursor_theme::effective_cursor_size().to_string();
    let xcursor_theme = crate::cursor_theme::effective_cursor_theme_name();
    let mut cmd = Command::new(&binary);
    cmd.args(args)
        .env("WAYLAND_SOCKET", child_fd.to_string())
        .env("WAYLAND_DISPLAY", socket_name)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XCURSOR_SIZE", xcursor_size)
        .env("XCURSOR_THEME", xcursor_theme)
        .env_remove("DISPLAY");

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
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        client
            .get_data::<ClientState>()
            .is_some_and(|data| data.is_trusted_shell)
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

                state.output.enter(&surface);
                let output_name = output
                    .as_ref()
                    .and_then(Output::from_resource)
                    .map(|out| out.name())
                    .unwrap_or_else(|| state.output.name());

                let out_size = state.core.output_size();
                let out_w = u32::try_from(out_size.width.max(1)).unwrap_or(1);
                let out_h = u32::try_from(out_size.height.max(1)).unwrap_or(1);

                let record = ShellPanelRecord {
                    id: numeric_id,
                    panel_key: panel_id.clone(),
                    surface,
                    resource: panel_resource.clone(),
                    client_id: client.id(),
                    role,
                    layer,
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
                    "created kylver_shell_panel_v1"
                );

                panel_resource.configure(out_w, out_h, 120, output_name);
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
            kylver_shell_manager_v1::Request::Destroy => {
                state.shell.remove_manager(resource);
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
        let pruned = state.shell.remove_panels_for_client(&client_id);
        if !pruned.is_empty() {
            info!(
                ?client_id,
                pruned_panels = pruned.len(),
                "pruned shell panels after kylver_shell_manager_v1 disconnect"
            );
        }
        state.sync_shell_exclusive_zone();
        state.sync_shell_keyboard_focus();
        state.refresh_pointer_focus(state.elapsed_ms());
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
                if let Some(panel) = state.shell.panel_mut(*panel_id)
                    && panel.visible != visible
                {
                    panel.visible = visible;
                    changed = true;
                }
                if changed {
                    state.sync_shell_exclusive_zone();
                    state.sync_shell_keyboard_focus();
                    let time_ms =
                        u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
                    state.refresh_pointer_focus(time_ms);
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
                    if headless_ack {
                        if let Some(prev) = panel.pending_commit.take()
                            && resource.is_alive()
                        {
                            resource.frame_done(prev.slot_idx, prev.frame_seq);
                        }
                        panel.last_frame_seq = Some(frame_seq);
                        resource.frame_done(slot_idx, frame_seq);
                    } else {
                        if let Some(prev) = panel.pending_commit.replace(meta)
                            && resource.is_alive()
                        {
                            resource.frame_done(prev.slot_idx, prev.frame_seq);
                        }
                        state.needs_redraw = true;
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
