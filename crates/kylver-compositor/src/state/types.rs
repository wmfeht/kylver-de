// SPDX-License-Identifier: MIT

//! Shared state types, constants, client metadata, and settings-launch helpers for [`KylverState`].

use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicU64},
    time::{Duration, Instant},
};

use kylver_core::{Action, KeyChord, OutputId, Rect, ResizeEdges, Size, WindowId};
use kylver_tokens::DEFAULT_SCROLL_FACTOR;
use smithay::{
    backend::input::Keycode,
    output::WeakOutput,
    reexports::{
        wayland_protocols::xdg::xdg_output::zv1::server::{
            zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1::ZxdgOutputV1,
        },
        wayland_server::{
            Client, DisplayHandle, Weak,
            backend::{ClientData, ClientId, DisconnectReason, GlobalId},
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
        },
    },
    utils::{Logical, Point, Serial, Size as SmithaySize},
    wayland::{
        compositor::{CompositorClientState, with_states},
        security_context::SecurityContext,
        shell::xdg::ToplevelSurface,
    },
    xwayland::xwm::XwmId,
};
use tracing::{debug, warn};

use super::KylverState;

/// Compositor-managed `zxdg_output_manager_v1` / `zxdg_output_v1` state allowing XWayland to
/// observe each independent output's exact native oriented physical resolution and non-overlapping
/// X11 position under `XWaylandScaleMode::Native` while regular Wayland clients receive standard
/// logical output geometry.
pub struct XdgOutputManager {
    _global: GlobalId,
    pub(super) instances: Vec<XdgOutputInstance>,
}

pub(super) struct XdgOutputInstance {
    pub(super) xdg_output: Weak<ZxdgOutputV1>,
    pub(super) wl_output: Weak<WlOutput>,
    pub(super) output: WeakOutput,
    pub(super) is_xwayland: bool,
    pub(super) last_logical_pos: Option<Point<i32, Logical>>,
    pub(super) last_logical_size: Option<SmithaySize<i32, Logical>>,
}

impl XdgOutputManager {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        let global = display.create_global::<KylverState, ZxdgOutputManagerV1, ()>(3, ());
        Self {
            _global: global,
            instances: Vec::new(),
        }
    }
}

/// User data attached to compositor-managed `zxdg_output_v1` resources.
#[derive(Debug, Default)]
pub struct KylverXdgOutputUserData;

/// Minimum elapsed time between accepted `xdg_system_bell_v1::ring` requests per client (or for
/// unattributed / global visual bell pulses) to prevent bell storms from misbehaving clients.
pub const BELL_MIN_INTERVAL: Duration = Duration::from_millis(150);

/// Maximum window after an overview `xdg_toplevel::close` request during which a transient modal
/// dialog (`xdg_toplevel::set_parent`) or `xdg_activation_v1` request triggers automatic
/// `"Save changes?"` modal rescue out of overview/Stash.
pub(super) const OVERVIEW_CLOSE_RESCUE_WINDOW: Duration = Duration::from_secs(10);

/// Visual decay duration for a compositor visual bell pulse.
pub const VISUAL_BELL_DURATION: Duration = Duration::from_millis(180);

/// Maximum parent/child traversal depth when resolving transitive `xdg_dialog_v1` modal chains
/// (protects against pathological or cyclic parent graphs).
pub(super) const MAX_MODAL_CHAIN_DEPTH: usize = 32;

/// Maximum number of active per-client entries retained in the system bell rate-limit map.
pub(super) const MAX_BELL_RATE_LIMIT_CLIENTS: usize = 256;

/// Throttled cadence for `wl_surface.frame` callbacks on inactive workspaces so hidden windows do
/// not spin at display refresh rate while still avoiding swapchain stalls in background apps.
///
/// Windows being actively captured as a toplevel screencast (or isolated single-window recording)
/// are exempted from this throttle and receive frame callbacks at normal active cadence.
pub const INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL: Duration = Duration::from_secs(1);

/// Classification of the `wl_surface::attach` buffer assignment pending on the current commit,
/// recorded in a pre-commit hook before `pending` merges into `current`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum PendingBufferCommitKind {
    #[default]
    None,
    NewBuffer,
    Removed,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct PendingCommitInfo {
    pub(super) kind: PendingBufferCommitKind,
    pub(super) visual_dirty: bool,
    pub(super) input_region_changed: bool,
}

#[derive(Debug, Default)]
pub(super) struct PendingCommitBufferFlag {
    pub(super) commits: Mutex<VecDeque<PendingCommitInfo>>,
}

/// Native Wayland `xdg_toplevel` that was unmapped via a null-buffer commit
/// (`wl_surface.attach(NULL)` + `commit`) while keeping its role object alive so the client can
/// later remap it.
pub(super) struct UnmappedWaylandToplevel {
    pub(super) surface: ToplevelSurface,
    pub(super) requested_maximized: Option<bool>,
    pub(super) requested_fullscreen: Option<bool>,
    pub(super) awaiting_initial_commit: bool,
}

/// Per-surface tracked output membership and last-emitted scale/transform preferences stored in
/// Smithay `SurfaceData::data_map`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceOutputState {
    /// Non-mirrored enabled outputs this surface has currently entered.
    pub entered: Vec<OutputId>,
    /// Last preferred fractional scale (in 1/120th units) pushed to this surface, or `0` before
    /// the first scale preference is emitted.
    pub last_scale_120: u32,
    /// Last preferred buffer transform quarter-turn (`0..=3`) pushed to this surface, or
    /// `u8::MAX` before the first transform preference is emitted.
    pub last_transform: u8,
}

impl Default for SurfaceOutputState {
    fn default() -> Self {
        Self {
            entered: Vec::new(),
            last_scale_120: 0,
            last_transform: u8::MAX,
        }
    }
}

/// Canonical Wayland `app_id` for the standalone Kylver Desktop Settings application.
pub const SETTINGS_APP_ID: &str = "org.kylver.Settings";

/// Canonical executable name for the standalone Kylver Desktop Settings application.
pub const SETTINGS_BIN_NAME: &str = "kylver-settings";

/// Single-instance Unix socket filename for `kylver-settings`.
pub(super) const SETTINGS_SOCKET_NAME: &str = "kylver-settings.sock";

/// Bounded timeout for non-blocking background focus pings to `kylver-settings.sock`.
const SETTINGS_SOCKET_TIMEOUT: Duration = Duration::from_millis(1000);

/// Outcome of handling a settings launch/focus request in the compositor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsLaunchOutcome {
    /// Focused an already-open `org.kylver.Settings` window and queued an async focus/navigation
    /// message over its single-instance Unix socket.
    Focused {
        /// Stable compositor window ID that received focus.
        window_id: WindowId,
    },
    /// Spawned a new `kylver-settings` process via [`Action::Spawn`].
    Spawned {
        /// Resolved executable path or binary name.
        program: String,
        /// Positional CLI arguments forwarded to `kylver-settings`.
        args: Vec<String>,
    },
    /// Failed to restore or focus an existing `org.kylver.Settings` window.
    Failed {
        /// Actionable failure reason for callers and logs.
        reason: String,
    },
}

/// Resolves the `kylver-settings` executable using `KYLVER_SETTINGS_BIN`, a sibling binary next to
/// `std::env::current_exe()`, or falling back to `"kylver-settings"` on `$PATH`.
#[must_use]
pub fn resolve_settings_binary() -> String {
    let env_override = std::env::var("KYLVER_SETTINGS_BIN").ok();
    let current_exe = std::env::current_exe().ok();
    resolve_settings_binary_with(env_override.as_deref(), current_exe.as_deref())
}

/// Deterministic helper backing [`resolve_settings_binary`] for isolated unit tests.
#[must_use]
pub fn resolve_settings_binary_with(
    env_override: Option<&str>,
    current_exe: Option<&Path>,
) -> String {
    if let Some(bin) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return bin.to_owned();
    }
    if let Some(sibling) = current_exe
        .and_then(Path::parent)
        .map(|dir| dir.join(SETTINGS_BIN_NAME))
        .filter(|path| path.is_file())
    {
        return sibling.to_string_lossy().into_owned();
    }
    SETTINGS_BIN_NAME.to_owned()
}

/// Maximum age accepted for an `xdg_activation_v1` token or its originating seat input serial.
pub const MAX_ACTIVATION_TOKEN_AGE: Duration = Duration::from_secs(10);

/// Maximum number of live `xdg_activation_v1` tokens retained concurrently so a malicious client
/// cannot exhaust compositor memory via token spam.
pub const MAX_ACTIVATION_TOKENS: usize = 128;

/// Maximum number of live `xdg_activation_v1` tokens retained concurrently for any single
/// non-shell Wayland client.
pub const MAX_ACTIVATION_TOKENS_PER_CLIENT: usize = 16;

/// Sub-cap on untrusted client tokens within [`MAX_ACTIVATION_TOKENS`] so a coordinated flood of
/// untrusted tokens never starves focused regular clients, trusted shell, or compositor launches.
pub(super) const MAX_UNTRUSTED_ACTIVATION_TOKENS: usize = MAX_ACTIVATION_TOKENS / 2;

/// Maximum number of recent seat input press serials retained for `xdg_activation_v1` validation.
pub(super) const MAX_RECENT_INPUT_SERIALS: usize = 32;

/// Creation-time validation verdict stored in `XdgActivationTokenData::user_data` by
/// `XdgActivationHandler::token_created`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivationTokenVerdict {
    /// `true` when the requesting client held valid activation authority at creation time (a
    /// trusted non-sandboxed shell peer, or a currently focused client presenting a recent seat
    /// input serial).
    pub trusted: bool,
}

/// Resolves the single-instance Unix socket path for `kylver-settings`
/// (`$XDG_RUNTIME_DIR/kylver-settings.sock`, falling back to
/// `$TMPDIR/kylver-runtime-<uid>/kylver-settings.sock`).
#[must_use]
pub fn settings_socket_path() -> PathBuf {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    settings_socket_path_with(runtime_dir.as_deref())
}

/// Deterministic helper backing [`settings_socket_path`] for isolated unit tests.
#[must_use]
pub fn settings_socket_path_with(xdg_runtime_dir: Option<&Path>) -> PathBuf {
    settings_socket_path_with_uid(xdg_runtime_dir, rustix::process::geteuid().as_raw())
}

/// Deterministic helper backing [`settings_socket_path`] accepting an explicit effective UID for
/// the private `0700` fallback runtime directory.
#[must_use]
pub fn settings_socket_path_with_uid(xdg_runtime_dir: Option<&Path>, uid: u32) -> PathBuf {
    let non_empty = xdg_runtime_dir.filter(|p| {
        p.to_str()
            .map_or_else(|| !p.as_os_str().is_empty(), |s| !s.trim().is_empty())
    });
    match non_empty {
        Some(dir) => dir.join(SETTINGS_SOCKET_NAME),
        None => kylver_protocol::ipc::private_fallback_runtime_dir_with_uid(uid)
            .join(SETTINGS_SOCKET_NAME),
    }
}

pub(super) fn send_settings_focus_async(socket_path: PathBuf, page: Option<String>) {
    let _ = std::thread::Builder::new()
        .name("kylver-settings-focus".to_owned())
        .spawn(move || {
            let Ok(mut stream) = UnixStream::connect(&socket_path) else {
                return;
            };
            let _ = stream.set_write_timeout(Some(SETTINGS_SOCKET_TIMEOUT));
            let _ = stream.set_read_timeout(Some(SETTINGS_SOCKET_TIMEOUT));
            let payload = serde_json::json!({
                "op": "focus",
                "page": page,
            });
            let Ok(mut encoded) = serde_json::to_vec(&payload) else {
                return;
            };
            encoded.push(b'\n');
            if stream.write_all(&encoded).is_err() || stream.flush().is_err() {
                return;
            }
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => tracing::warn!(
                    path = %socket_path.display(),
                    "kylver-settings closed focus socket without acknowledging activation"
                ),
                Ok(_) => {
                    if let Ok(resp) = serde_json::from_str::<serde_json::Value>(line.trim())
                        && resp.get("ok").and_then(serde_json::Value::as_bool) == Some(false)
                    {
                        let err = resp
                            .get("error")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("unknown activation error");
                        tracing::warn!(
                            path = %socket_path.display(),
                            error = err,
                            "kylver-settings reported activation failure"
                        );
                    }
                }
                Err(err) => tracing::warn!(
                    path = %socket_path.display(),
                    error = %err,
                    "kylver-settings focus ping did not receive acknowledgement"
                ),
            }
        });
}

/// Active client-supplied drag-and-drop preview surface and accumulated hotspot offset.
#[derive(Debug, Clone)]
pub struct DndIcon {
    /// Drag preview `wl_surface` supplied to `wl_data_device::start_drag`.
    pub surface: WlSurface,
    /// Accumulated surface attach/offset delta relative to the pointer hotspot.
    pub offset: Point<i32, Logical>,
}

/// Axis latched once an overview 3-finger swipe crosses the deadzone threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SwipeAxis {
    Horizontal,
    Vertical,
}

/// Active multi-finger touchpad swipe gesture tracking accumulators and smoothed velocity.
#[derive(Debug, Clone, Copy)]
pub(super) struct ActiveSwipeGesture {
    pub(super) fingers: u32,
    pub(super) accum_dx: f64,
    pub(super) accum_dy: f64,
    pub(super) last_time_ms: u32,
    pub(super) vx: f64,
    pub(super) vy: f64,
    pub(super) locked_axis: Option<SwipeAxis>,
}

/// Ownership decision recorded when a multi-finger touchpad gesture begins, ensuring updates and
/// completion events stay routed consistently to either the compositor or the focused Wayland
/// client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveGestureOwner {
    /// Compositor-owned workspace / layout swipe (`config.gestures.workspace_swipe_fingers`).
    CompositorWorkspace,
    /// Compositor-owned overview toggle / pan swipe (`config.gestures.overview_swipe_fingers`).
    CompositorOverview,
    /// Client-owned `zwp_pointer_gesture_swipe_v1` swipe forwarded via `PointerHandle`.
    ClientSwipe,
    /// Client-owned `zwp_pointer_gesture_pinch_v1` pinch forwarded via `PointerHandle`.
    ClientPinch,
    /// Client-owned `zwp_pointer_gesture_hold_v1` hold forwarded via `PointerHandle`.
    ClientHold,
}

/// Originating hardware device context supplied by backend input loops (such as `libinput` on DRM)
/// alongside `InputEvent`s.
#[derive(Debug, Clone, PartialEq)]
pub struct InputDeviceContext {
    /// Kernel sysfs device name (e.g. `"event4"`), if known.
    pub sysname: Option<String>,
    /// Effective scroll delta multiplier for this device (clamped to `0.1..=10.0`).
    pub scroll_factor: f64,
    /// Optional Wayland output connector name mapped to this touchscreen or graphics tablet.
    pub mapped_output: Option<String>,
}

impl Default for InputDeviceContext {
    fn default() -> Self {
        Self {
            sysname: None,
            scroll_factor: DEFAULT_SCROLL_FACTOR,
            mapped_output: None,
        }
    }
}

/// Outcome of handling a key press while global overview mode is active.
pub(super) enum OverviewKeyOutcome {
    Actions(Vec<Action>),
    CloseWindow(WindowId),
    Swallow,
}

/// Ownership tag attached to compositor-managed Wayland selections
/// (`SelectionHandler::SelectionUserData`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionOrigin {
    /// Selection bridged from an active XWayland [`XwmId`] instance.
    XWayland(XwmId),
    /// Selection persisted in-memory by the compositor under a monotonic generation counter.
    CompositorPersisted(u64),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ShellRestartPhase {
    #[default]
    Idle,
    WaitingForConnect {
        connect_seq_before: u64,
    },
    Failed(String),
}

/// Per-client Wayland state attached to each connected client.
#[derive(Default)]
pub struct ClientState {
    /// Smithay compositor state tracked per Wayland client.
    pub compositor_state: CompositorClientState,
    /// Whether this Wayland client is the privileged out-of-process `kylver-shell` daemon
    /// allowed to see and bind `kylver_shell_manager_v1`.
    pub is_trusted_shell: bool,
    /// Verified peer PID when authenticated externally via `SO_PEERCRED` in
    /// `ShellOwnershipMode::ExternalSystemd` mode.
    pub trusted_shell_pid: Option<i32>,
    /// Optional `wp_security_context_v1` sandbox identity attached to clients accepted over a
    /// security-context listener socket (e.g. Flatpak or container sandboxes).
    pub security_context: Option<SecurityContext>,
    /// Per-client liveness flag set to `true` when [`ClientData::disconnected`] fires, allowing
    /// O(1) lock-free and syscall-free ownership tracking for clipboard persistence.
    disconnected: Arc<std::sync::atomic::AtomicBool>,
}

impl ClientState {
    /// Constructs a privileged [`ClientState`] for a trusted `kylver-shell` connection.
    #[must_use]
    pub fn trusted_shell() -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            is_trusted_shell: true,
            trusted_shell_pid: None,
            security_context: None,
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Constructs a privileged [`ClientState`] for an externally authenticated
    /// `kylver-shell.service` peer identified by `SO_PEERCRED`.
    #[must_use]
    pub fn trusted_external_shell(pid: i32) -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            is_trusted_shell: true,
            trusted_shell_pid: Some(pid),
            security_context: None,
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Constructs a sandboxed [`ClientState`] tagged with a `wp_security_context_v1`
    /// [`SecurityContext`]. Sandboxed clients are never marked as trusted shell peers.
    #[must_use]
    pub fn sandboxed(context: SecurityContext) -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            is_trusted_shell: false,
            trusted_shell_pid: None,
            security_context: Some(context),
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Returns `true` when this client connected through a `wp_security_context_v1` sandboxed
    /// listener socket.
    #[must_use]
    pub const fn is_sandboxed(&self) -> bool {
        self.security_context.is_some()
    }

    /// Returns a shared handle to this client's per-client disconnect flag.
    #[must_use]
    pub(crate) fn disconnect_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.disconnected)
    }
}

/// Returns `true` when `client` is sandboxed via `wp_security_context_v1` or lacks a
/// [`ClientState`] attachment (fail-closed, blocking XWayland and untrusted sockets from
/// privileged Wayland globals).
#[must_use]
pub fn client_is_sandboxed(client: &Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_none_or(ClientState::is_sandboxed)
}

impl ClientData for ClientState {
    fn initialized(&self, client_id: ClientId) {
        debug!(?client_id, "wayland client connected");
    }

    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        self.disconnected
            .store(true, std::sync::atomic::Ordering::Release);
        if self.is_trusted_shell {
            warn!(
                ?client_id,
                trusted_shell_pid = ?self.trusted_shell_pid,
                ?reason,
                "trusted kylver-shell Wayland client disconnected"
            );
        } else if matches!(reason, DisconnectReason::ProtocolError(_)) {
            warn!(
                ?client_id,
                ?reason,
                "wayland client disconnected due to protocol error"
            );
        } else {
            debug!(?client_id, ?reason, "wayland client disconnected");
        }
    }
}

/// Upper bound on catch-up key-repeat dispatches executed within a single event-loop poll so a
/// transient stall or suspend/resume gap cannot flood `kylver-shell` with a burst of steps.
pub(super) const MAX_KEY_REPEAT_TICKS_PER_POLL: usize = 8;

/// Active compositor-side auto-repeat schedule for a held repeatable hardware or compositor key
/// (e.g. `XF86AudioRaiseVolume`, `XF86MonBrightnessUp`, `XF86KbdBrightnessUp`, `ResizeFocused`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ActiveKeyRepeat {
    pub(super) keycode: Keycode,
    pub(super) chord: KeyChord,
    pub(super) next_fire: Instant,
    pub(super) interval: Duration,
}

/// TTL for pending ghost-card launch workspace affinity entries (`15 s`).
pub(super) const GHOST_LAUNCH_AFFINITY_TTL: Duration = Duration::from_secs(15);

/// Maximum concurrent pending ghost-card launch affinity entries tracked by [`KylverState`].
pub(super) const MAX_PENDING_GHOST_LAUNCH_AFFINITIES: usize = 16;

/// Short-lived launch affinity recorded when executing `Effect::LaunchDesktopApp` so slow-starting
/// applications still map onto the workspace where the user triggered the ghost launch even if the
/// user switches workspaces during startup.
#[derive(Debug, Clone)]
pub(super) struct PendingGhostLaunchAffinity {
    pub(super) request_id: u64,
    pub(super) desktop_id: String,
    pub(super) app_id: String,
    pub(super) exec_basename: String,
    pub(super) target_workspace: u32,
    pub(super) target_output: OutputId,
    pub(super) expires_at: Instant,
}

fn candidate_matches_app_id(candidate: &str, needle: &str, needle_leaf: &str) -> bool {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.eq_ignore_ascii_case(needle) {
        return true;
    }
    let cand_leaf = trimmed.rsplit('.').next().unwrap_or(trimmed);
    if cand_leaf.is_empty() {
        return false;
    }
    cand_leaf.eq_ignore_ascii_case(needle) || cand_leaf.eq_ignore_ascii_case(needle_leaf)
}

impl PendingGhostLaunchAffinity {
    pub(super) fn matches_app_id(&self, incoming_app_id: &str) -> bool {
        let needle = incoming_app_id.trim();
        if needle.is_empty() {
            return false;
        }
        let needle_leaf = needle.rsplit('.').next().unwrap_or(needle);
        [&self.app_id, &self.desktop_id, &self.exec_basename]
            .iter()
            .any(|cand| candidate_matches_app_id(cand, needle, needle_leaf))
    }
}

/// Cached desktop application metadata synced from `kylver-shell` over `kylver_shell_v1` v6 for
/// ghost card rendering (icon lookup, display name) and disconnected-shell fallback execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedGhostAppMeta {
    /// Canonical `.desktop` entry ID (e.g. `"org.gimp.GIMP"`).
    pub desktop_id: String,
    /// Localized display name (e.g. `"GIMP"`).
    pub name: String,
    /// Wayland `app_id` / `StartupWMClass`.
    pub app_id: String,
    /// Basename of the `.desktop` executable (e.g. `"gimp"`, `"firefox"`).
    pub exec_basename: String,
    /// Raw `.desktop` `Icon=` name.
    pub icon_name: String,
    /// Resolved absolute path to the PNG/SVG icon file on disk, if available.
    pub icon_path: Option<String>,
    /// Fallback command argv used when `kylver-shell` is disconnected.
    pub exec_argv: Vec<String>,
    /// Whether the `.desktop` entry specifies `Terminal=true`.
    pub terminal: bool,
}

/// Tracks an unmapped Wayland `xdg_toplevel` until its first buffer commit or explicit user move
/// so a subsequent `xdg_toplevel::set_parent` can relocate the child onto its parent's workspace
/// and output while cleanly restoring focus and any temporarily exited fullscreen/maximized state
/// on the previously active workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PendingToplevelPlacement {
    pub(super) initial_workspace: u32,
    /// The client requested maximize before parent/modal placement settled.
    pub(super) client_maximize: bool,
    pub(super) prev_focus: Option<WindowId>,
    pub(super) exited_fullscreen: Vec<WindowId>,
    pub(super) prev_last_fullscreen_focus: Option<WindowId>,
    pub(super) exited_maximized: Vec<WindowId>,
    pub(super) prev_last_maximized_focus: Option<WindowId>,
}

/// Edge alignment used to anchor a window's stale client buffer inside `content_rect` while a
/// top- or left-edge resize is in progress or awaiting the client's matching commit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContentResizeAnchor {
    /// Anchor the right edge of stale client content to `content_rect.x + content_rect.width`
    /// (used when dragging the left edge).
    pub anchor_right: bool,
    /// Anchor the bottom edge of stale client content to `content_rect.y + content_rect.height`
    /// (used when dragging the top edge).
    pub anchor_bottom: bool,
}

impl ContentResizeAnchor {
    /// Derives the opposite-edge content anchor from interactive [`ResizeEdges`].
    #[must_use]
    pub const fn from_edges(edges: ResizeEdges) -> Self {
        Self {
            anchor_right: edges.left && !edges.right,
            anchor_bottom: edges.top && !edges.bottom,
        }
    }

    /// Returns `true` if either horizontal-right or vertical-bottom anchoring is active.
    #[must_use]
    pub const fn is_anchored(self) -> bool {
        self.anchor_right || self.anchor_bottom
    }
}

/// Computes the logical `(dx, dy)` offset applied to client surface content inside `content_rect`
/// so stale buffers stay pinned to the fixed opposite edge(s) during top/left edge resizes.
///
/// Works for both growing (`content_rect > committed`, shifting right/down) and shrinking
/// (`content_rect < committed`, shifting left/up so the moving edge clips rather than the fixed
/// edge).
#[must_use]
pub fn compute_resize_anchor_offset(
    content_rect: Rect,
    committed: Size,
    anchor: ContentResizeAnchor,
) -> (f32, f32) {
    let dx = if anchor.anchor_right && committed.width > 0 {
        content_rect.width - committed.width as f32
    } else {
        0.0
    };
    let dy = if anchor.anchor_bottom && committed.height > 0 {
        content_rect.height - committed.height as f32
    } else {
        0.0
    };
    (dx, dy)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PendingResizeAnchor {
    pub(super) anchor: ContentResizeAnchor,
    pub(super) serial: Option<Serial>,
    pub(super) target_content_size: Size,
}

/// Cached logical buffer size stored on a `wl_surface`'s `data_map` so headless sessions
/// (`track_renderer_buffers == false`, where Smithay's `RendererSurfaceState` is not populated)
/// retain each mapped surface's logical buffer bounds across subsequent bufferless commits.
#[derive(Debug, Default)]
pub(super) struct CachedSurfaceBufferSize {
    pub(super) logical_buffer_size: Mutex<Option<Size>>,
}

/// Advances on every `wl_surface.commit()` that attaches/removes a buffer or carries visual damage,
/// enabling dirty-region caches (such as frosted-glass panel backdrop blur) to detect every client
/// frame commit even when DMA-BUF swapchains reuse buffer IDs or omit explicit damage rects.
#[derive(Debug, Default)]
pub(crate) struct SurfaceContentCommitSeq(pub(super) AtomicU64);

/// Returns the current monotonic visual/buffer commit sequence for `surface` (`0` if never
/// committed with a buffer or visual damage).
#[must_use]
pub(crate) fn surface_content_commit_seq(surface: &WlSurface) -> u64 {
    with_states(surface, |states| {
        states
            .data_map
            .get::<SurfaceContentCommitSeq>()
            .map_or(0, |seq| seq.0.load(std::sync::atomic::Ordering::Relaxed))
    })
}

/// Decodes XKB `XF86_Switch_VT_1..=XF86_Switch_VT_12` keysyms (`Ctrl+Alt+F1..F12`) into Linux
/// virtual terminal numbers `1..=12`.
#[must_use]
pub const fn vt_switch_target(raw_keysym: u32) -> Option<i32> {
    const XF86_SWITCH_VT_1: u32 = 0x1008_fe01;
    const XF86_SWITCH_VT_12: u32 = 0x1008_fe0c;
    if raw_keysym >= XF86_SWITCH_VT_1 && raw_keysym <= XF86_SWITCH_VT_12 {
        Some((raw_keysym - XF86_SWITCH_VT_1 + 1) as i32)
    } else {
        None
    }
}
