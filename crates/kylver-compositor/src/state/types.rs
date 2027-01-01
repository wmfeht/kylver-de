// SPDX-License-Identifier: MIT

use std::{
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
        compositor::{Cacheable, CompositorClientState, with_states},
        security_context::SecurityContext,
        shell::xdg::ToplevelSurface,
    },
    xwayland::xwm::XwmId,
};
use tracing::{debug, warn};

use super::KylverState;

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

#[derive(Debug, Default)]
pub struct KylverXdgOutputUserData;

pub const BELL_MIN_INTERVAL: Duration = Duration::from_millis(150);

pub(super) const OVERVIEW_CLOSE_RESCUE_WINDOW: Duration = Duration::from_secs(10);

pub const VISUAL_BELL_DURATION: Duration = Duration::from_millis(180);

pub(super) const MAX_MODAL_CHAIN_DEPTH: usize = 32;

pub(super) const MAX_BELL_RATE_LIMIT_CLIENTS: usize = 256;

pub const INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL: Duration = Duration::from_secs(1);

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

impl Cacheable for PendingCommitInfo {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        std::mem::take(self)
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        if self.kind != PendingBufferCommitKind::None {
            into.kind = self.kind;
        }
        into.visual_dirty |= self.visual_dirty;
        into.input_region_changed |= self.input_region_changed;
    }
}

pub(super) struct UnmappedWaylandToplevel {
    pub(super) surface: ToplevelSurface,
    pub(super) requested_maximized: Option<bool>,
    pub(super) requested_fullscreen: Option<bool>,
    pub(super) awaiting_initial_commit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceOutputState {
    pub entered: Vec<OutputId>,
    pub last_scale_120: u32,
    pub last_output_scale_120: u32,
    pub last_transform: u8,
}

impl Default for SurfaceOutputState {
    fn default() -> Self {
        Self {
            entered: Vec::new(),
            last_scale_120: 0,
            last_output_scale_120: 0,
            last_transform: u8::MAX,
        }
    }
}

pub const SETTINGS_APP_ID: &str = "org.kylver.Settings";

pub const SETTINGS_BIN_NAME: &str = "kylver-settings";

pub(super) const SETTINGS_SOCKET_NAME: &str = "kylver-settings.sock";

const SETTINGS_SOCKET_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsLaunchOutcome {
    Focused { window_id: WindowId },
    Spawned { program: String, args: Vec<String> },
    Failed { reason: String },
}

#[must_use]
pub fn resolve_settings_binary() -> String {
    let env_override = std::env::var("KYLVER_SETTINGS_BIN").ok();
    let current_exe = std::env::current_exe().ok();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    resolve_settings_binary_with_home(
        env_override.as_deref(),
        current_exe.as_deref(),
        home.as_deref(),
    )
}

#[must_use]
pub fn resolve_settings_binary_with(
    env_override: Option<&str>,
    current_exe: Option<&Path>,
) -> String {
    resolve_settings_binary_with_home(env_override, current_exe, None)
}

#[must_use]
pub fn resolve_settings_binary_with_home(
    env_override: Option<&str>,
    current_exe: Option<&Path>,
    home: Option<&Path>,
) -> String {
    let env_bin = env_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new);
    kylver_tokens::resolve_companion_binary_with(
        SETTINGS_BIN_NAME,
        env_bin,
        current_exe,
        home,
        false,
    )
    .to_string_lossy()
    .into_owned()
}

pub const MAX_ACTIVATION_TOKEN_AGE: Duration = Duration::from_secs(10);

pub const MAX_ACTIVATION_TOKENS: usize = 128;

pub const MAX_ACTIVATION_TOKENS_PER_CLIENT: usize = 16;

pub(super) const MAX_UNTRUSTED_ACTIVATION_TOKENS: usize = MAX_ACTIVATION_TOKENS / 2;

pub(super) const MAX_RECENT_INPUT_SERIALS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivationTokenVerdict {
    pub trusted: bool,
}

#[must_use]
pub fn settings_socket_path() -> PathBuf {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    settings_socket_path_with(runtime_dir.as_deref())
}

#[must_use]
pub fn settings_socket_path_with(xdg_runtime_dir: Option<&Path>) -> PathBuf {
    settings_socket_path_with_uid(xdg_runtime_dir, rustix::process::geteuid().as_raw())
}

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

#[derive(Debug, Clone)]
pub struct DndIcon {
    pub surface: WlSurface,
    pub offset: Point<i32, Logical>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SwipeAxis {
    Horizontal,
    Vertical,
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveGestureOwner {
    CompositorWorkspace,
    CompositorOverview,
    ClientSwipe,
    ClientPinch,
    ClientHold,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InputDeviceContext {
    pub sysname: Option<String>,
    pub scroll_factor: f64,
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

pub(super) enum OverviewKeyOutcome {
    Actions(Vec<Action>),
    CloseWindow(WindowId),
    Swallow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionOrigin {
    XWayland(XwmId),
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

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    pub is_trusted_shell: bool,
    pub trusted_shell_pid: Option<i32>,
    pub is_trusted_portal: bool,
    pub trusted_portal_pid: Option<i32>,
    pub security_context: Option<SecurityContext>,
    disconnected: Arc<std::sync::atomic::AtomicBool>,
}

impl ClientState {
    #[must_use]
    pub fn trusted_shell() -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            is_trusted_shell: true,
            trusted_shell_pid: None,
            is_trusted_portal: false,
            trusted_portal_pid: None,
            security_context: None,
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    #[must_use]
    pub fn trusted_external_shell(pid: i32) -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            is_trusted_shell: true,
            trusted_shell_pid: Some(pid),
            is_trusted_portal: false,
            trusted_portal_pid: None,
            security_context: None,
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    #[must_use]
    pub fn trusted_portal() -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            is_trusted_shell: false,
            trusted_shell_pid: None,
            is_trusted_portal: true,
            trusted_portal_pid: None,
            security_context: None,
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    #[must_use]
    pub fn trusted_external_portal(pid: i32) -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            is_trusted_shell: false,
            trusted_shell_pid: None,
            is_trusted_portal: true,
            trusted_portal_pid: Some(pid),
            security_context: None,
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    #[must_use]
    pub fn sandboxed(context: SecurityContext) -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            is_trusted_shell: false,
            trusted_shell_pid: None,
            is_trusted_portal: false,
            trusted_portal_pid: None,
            security_context: Some(context),
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    #[must_use]
    pub const fn is_sandboxed(&self) -> bool {
        self.security_context.is_some()
    }

    #[must_use]
    pub(crate) fn disconnect_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.disconnected)
    }
}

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

pub(super) const MAX_KEY_REPEAT_TICKS_PER_POLL: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ActiveKeyRepeat {
    pub(super) keycode: Keycode,
    pub(super) chord: KeyChord,
    pub(super) next_fire: Instant,
    pub(super) interval: Duration,
}

pub(super) const GHOST_LAUNCH_AFFINITY_TTL: Duration = Duration::from_secs(15);

pub(super) const MAX_PENDING_GHOST_LAUNCH_AFFINITIES: usize = 16;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedGhostAppMeta {
    pub desktop_id: String,
    pub name: String,
    pub app_id: String,
    pub exec_basename: String,
    pub icon_name: String,
    pub icon_path: Option<String>,
    pub exec_argv: Vec<String>,
    pub terminal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PendingToplevelPlacement {
    pub(super) initial_workspace: u32,
    pub(super) client_maximize: bool,
    pub(super) prev_focus: Option<WindowId>,
    pub(super) exited_fullscreen: Vec<WindowId>,
    pub(super) prev_last_fullscreen_focus: Option<WindowId>,
    pub(super) exited_maximized: Vec<WindowId>,
    pub(super) prev_last_maximized_focus: Option<WindowId>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContentResizeAnchor {
    pub anchor_right: bool,
    pub anchor_bottom: bool,
}

impl ContentResizeAnchor {
    #[must_use]
    pub const fn from_edges(edges: ResizeEdges) -> Self {
        Self {
            anchor_right: edges.left && !edges.right,
            anchor_bottom: edges.top && !edges.bottom,
        }
    }

    #[must_use]
    pub const fn is_anchored(self) -> bool {
        self.anchor_right || self.anchor_bottom
    }
}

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

#[derive(Debug, Default)]
pub(super) struct CachedSurfaceBufferSize {
    pub(super) logical_buffer_size: Mutex<Option<Size>>,
}

#[derive(Debug, Default)]
pub(crate) struct SurfaceContentCommitSeq(pub(super) AtomicU64);

#[must_use]
pub(crate) fn surface_content_commit_seq(surface: &WlSurface) -> u64 {
    with_states(surface, |states| {
        states
            .data_map
            .get::<SurfaceContentCommitSeq>()
            .map_or(0, |seq| seq.0.load(std::sync::atomic::Ordering::Relaxed))
    })
}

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
