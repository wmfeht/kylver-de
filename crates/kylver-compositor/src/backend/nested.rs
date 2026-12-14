//! Nested windowed dev backend (`winit` + `wgpu::Surface` Stage B pipeline).
//!
//! Runs `kylver` inside an existing host Wayland/X11 desktop session for rapid local iteration
//! without switching TTYs, presenting directly through the exact same Stage B single-pass
//! [`StageBSceneHost`] + [`MemfdPanelHost`] (`InternalTexture` mode) + `kylver-ssd` +
//! frosted-glass backdrop blur pipeline as bare-metal DRM/KMS.
//!
//! This module is 100% safe Rust (zero `unsafe` blocks).

use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context;
use kylver_core::{Action, DpmsMode, Rect, Size};
use kylver_gpu::{GpuError, MemfdPanelHost, OutputTransform, VulkanHostContext};
use kylver_ssd::SsdNegotiationPolicy;
use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisRelativeDirection, AxisSource, ButtonState, Device,
        DeviceCapability, Event, GestureBeginEvent, GestureEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, InputBackend, InputEvent, KeyState,
        KeyboardKeyEvent, Keycode, PointerAxisEvent, PointerButtonEvent,
        PointerMotionAbsoluteEvent, TouchCancelEvent, TouchDownEvent, TouchEvent, TouchFrameEvent,
        TouchMotionEvent, TouchSlot, TouchUpEvent, UnusedEvent,
    },
    desktop::PopupManager,
    reexports::{
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback,
        wayland_server::Display,
    },
};
use tracing::{debug, info, warn};
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{ElementState, MouseButton, MouseScrollDelta, Touch, TouchPhase, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{NativeKeyCode, PhysicalKey},
    platform::{
        pump_events::{EventLoopExtPumpEvents, PumpStatus},
        scancode::PhysicalKeyExtScancode,
    },
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{CursorIcon, Window, WindowAttributes, WindowId as WinitWindowId},
};

use crate::{
    CompositorConfig, LockerPollOutcome, LockerSupervisor, SdNotifyGuard, ShellOwnershipMode,
    ShellSupervisor,
    autostart::AutostartRunner,
    backend::scene::{OutputRenderTargetSpec, StageBRenderOptions, StageBSceneHost},
    build_session_env,
    dbus::DbusBridge,
    dpms::{
        DpmsController, InputWakeKind, OutputPowerState, classify_evdev_key_wake,
        should_wake_on_input,
    },
    ipc::{IpcServer, resolve_control_socket_path},
    logind::{LogindBridge, LogindConfig, SleepInhibitState},
    monitors::logical_output_size,
    poll_shell_supervisor,
    presentation::{
        PendingPresentationFeedbacks, compute_presentation_refresh, current_clock_duration,
        mode_frame_interval,
    },
    security_context::SecurityContextHost,
    session::SessionEnvSync,
    shell_protocol::{ExternalShellTrustConfig, classify_accepted_client},
    signals::ShutdownSignalWatcher,
    spawn_initial_command,
    ssd_input::{
        SsdCursorIcon, SsdHoverState, SsdPointerOutcome, has_obstructing_panel_at,
        has_override_redirect_at, route_ssd_button_press_with_policy,
    },
    state::{INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL, KylverState},
    write_ready_file,
    xwayland::{ManagedWindow, XWaylandHost},
};

/// Linux input event code for the primary (left) mouse button (`BTN_LEFT`).
pub const BTN_LEFT: u32 = 0x110;
/// Linux input event code for the secondary (right) mouse button (`BTN_RIGHT`).
pub const BTN_RIGHT: u32 = 0x111;
/// Linux input event code for the middle mouse button (`BTN_MIDDLE`).
pub const BTN_MIDDLE: u32 = 0x112;
/// Linux input event code for the forward side mouse button (`BTN_FORWARD`).
pub const BTN_FORWARD: u32 = 0x115;
/// Linux input event code for the back side mouse button (`BTN_BACK`).
pub const BTN_BACK: u32 = 0x116;

/// Target frame pacing interval for the nested development event loop (~60 Hz).
const NESTED_FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// Marker type implementing [`smithay::backend::input::InputBackend`] for translated nested
/// `winit` input events fed into [`KylverState::handle_input_event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NestedInputBackend;

/// Virtual input device descriptor attached to translated nested `winit` events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedInputDevice;

impl Device for NestedInputDevice {
    fn id(&self) -> String {
        String::from("winit-nested")
    }

    fn name(&self) -> String {
        String::from("kylver nested winit virtual input")
    }

    fn has_capability(&self, capability: DeviceCapability) -> bool {
        matches!(
            capability,
            DeviceCapability::Keyboard
                | DeviceCapability::Pointer
                | DeviceCapability::Touch
                | DeviceCapability::Gesture
        )
    }

    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }

    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

/// Translated keyboard key event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedKeyboardEvent {
    time_us: u64,
    scancode: u32,
    count: u32,
    state: KeyState,
}

impl NestedKeyboardEvent {
    /// Returns the raw Linux evdev scancode (before the `+ 8` XKB offset).
    #[must_use]
    pub const fn scancode(&self) -> u32 {
        self.scancode
    }
}

impl Event<NestedInputBackend> for NestedKeyboardEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl KeyboardKeyEvent<NestedInputBackend> for NestedKeyboardEvent {
    fn key_code(&self) -> Keycode {
        Keycode::from(self.scancode.saturating_add(8))
    }

    fn state(&self) -> KeyState {
        self.state
    }

    fn count(&self) -> u32 {
        self.count
    }
}

/// Translated absolute pointer motion event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NestedPointerMotionAbsoluteEvent {
    time_us: u64,
    normalized_x: f64,
    normalized_y: f64,
    phys_x: f64,
    phys_y: f64,
}

impl Event<NestedInputBackend> for NestedPointerMotionAbsoluteEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl PointerMotionAbsoluteEvent<NestedInputBackend> for NestedPointerMotionAbsoluteEvent {}

impl AbsolutePositionEvent<NestedInputBackend> for NestedPointerMotionAbsoluteEvent {
    fn x(&self) -> f64 {
        self.phys_x
    }

    fn y(&self) -> f64 {
        self.phys_y
    }

    fn x_transformed(&self, width: i32) -> f64 {
        (self.normalized_x * f64::from(width.max(0))).max(0.0)
    }

    fn y_transformed(&self, height: i32) -> f64 {
        (self.normalized_y * f64::from(height.max(0))).max(0.0)
    }
}

/// Translated pointer button event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedPointerButtonEvent {
    time_us: u64,
    button_code: u32,
    state: ButtonState,
}

impl Event<NestedInputBackend> for NestedPointerButtonEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl PointerButtonEvent<NestedInputBackend> for NestedPointerButtonEvent {
    fn button_code(&self) -> u32 {
        self.button_code
    }

    fn state(&self) -> ButtonState {
        self.state
    }
}

/// Translated pointer scroll axis event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NestedPointerAxisEvent {
    time_us: u64,
    delta: MouseScrollDelta,
}

impl Event<NestedInputBackend> for NestedPointerAxisEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl PointerAxisEvent<NestedInputBackend> for NestedPointerAxisEvent {
    fn source(&self) -> AxisSource {
        match self.delta {
            MouseScrollDelta::LineDelta(_, _) => AxisSource::Wheel,
            MouseScrollDelta::PixelDelta(_) => AxisSource::Continuous,
        }
    }

    fn amount(&self, axis: Axis) -> Option<f64> {
        match (axis, self.delta) {
            (Axis::Horizontal, MouseScrollDelta::PixelDelta(delta)) => Some(-delta.x),
            (Axis::Vertical, MouseScrollDelta::PixelDelta(delta)) => Some(-delta.y),
            (_, MouseScrollDelta::LineDelta(_, _)) => None,
        }
    }

    fn amount_v120(&self, axis: Axis) -> Option<f64> {
        match (axis, self.delta) {
            (Axis::Horizontal, MouseScrollDelta::LineDelta(x, _)) => Some(-f64::from(x) * 120.0),
            (Axis::Vertical, MouseScrollDelta::LineDelta(_, y)) => Some(-f64::from(y) * 120.0),
            (_, MouseScrollDelta::PixelDelta(_)) => None,
        }
    }

    fn relative_direction(&self, _axis: Axis) -> AxisRelativeDirection {
        AxisRelativeDirection::Identical
    }
}

/// Translated touch down or touch motion event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NestedTouchPositionEvent {
    time_us: u64,
    slot: TouchSlot,
    normalized_x: f64,
    normalized_y: f64,
    phys_x: f64,
    phys_y: f64,
}

impl Event<NestedInputBackend> for NestedTouchPositionEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl TouchEvent<NestedInputBackend> for NestedTouchPositionEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl AbsolutePositionEvent<NestedInputBackend> for NestedTouchPositionEvent {
    fn x(&self) -> f64 {
        self.phys_x
    }

    fn y(&self) -> f64 {
        self.phys_y
    }

    fn x_transformed(&self, width: i32) -> f64 {
        (self.normalized_x * f64::from(width.max(0))).max(0.0)
    }

    fn y_transformed(&self, height: i32) -> f64 {
        (self.normalized_y * f64::from(height.max(0))).max(0.0)
    }
}

impl TouchDownEvent<NestedInputBackend> for NestedTouchPositionEvent {}
impl TouchMotionEvent<NestedInputBackend> for NestedTouchPositionEvent {}

/// Translated touch contact release event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedTouchUpEvent {
    time_us: u64,
    slot: TouchSlot,
}

impl Event<NestedInputBackend> for NestedTouchUpEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl TouchEvent<NestedInputBackend> for NestedTouchUpEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl TouchUpEvent<NestedInputBackend> for NestedTouchUpEvent {}

/// Translated touch cancellation event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedTouchCancelEvent {
    time_us: u64,
    slot: TouchSlot,
}

impl Event<NestedInputBackend> for NestedTouchCancelEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl TouchEvent<NestedInputBackend> for NestedTouchCancelEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl TouchCancelEvent<NestedInputBackend> for NestedTouchCancelEvent {}

/// Translated touch frame terminator event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedTouchFrameEvent {
    time_us: u64,
}

impl Event<NestedInputBackend> for NestedTouchFrameEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl TouchFrameEvent<NestedInputBackend> for NestedTouchFrameEvent {}

/// Translated pinch-gesture begin event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedGesturePinchBeginEvent {
    time_us: u64,
    fingers: u32,
}

impl Event<NestedInputBackend> for NestedGesturePinchBeginEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl GestureBeginEvent<NestedInputBackend> for NestedGesturePinchBeginEvent {
    fn fingers(&self) -> u32 {
        self.fingers
    }
}

impl GesturePinchBeginEvent<NestedInputBackend> for NestedGesturePinchBeginEvent {}

/// Translated pinch-gesture update event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NestedGesturePinchUpdateEvent {
    time_us: u64,
    scale: f64,
}

impl Event<NestedInputBackend> for NestedGesturePinchUpdateEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl GesturePinchUpdateEvent<NestedInputBackend> for NestedGesturePinchUpdateEvent {
    fn delta_x(&self) -> f64 {
        0.0
    }

    fn delta_y(&self) -> f64 {
        0.0
    }

    fn scale(&self) -> f64 {
        self.scale
    }

    fn rotation(&self) -> f64 {
        0.0
    }
}

/// Translated pinch-gesture end/cancel event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedGesturePinchEndEvent {
    time_us: u64,
    cancelled: bool,
}

impl Event<NestedInputBackend> for NestedGesturePinchEndEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl GestureEndEvent<NestedInputBackend> for NestedGesturePinchEndEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
}

impl GesturePinchEndEvent<NestedInputBackend> for NestedGesturePinchEndEvent {}

impl InputBackend for NestedInputBackend {
    type Device = NestedInputDevice;
    type KeyboardKeyEvent = NestedKeyboardEvent;
    type PointerAxisEvent = NestedPointerAxisEvent;
    type PointerButtonEvent = NestedPointerButtonEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = NestedPointerMotionAbsoluteEvent;

    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = NestedGesturePinchBeginEvent;
    type GesturePinchUpdateEvent = NestedGesturePinchUpdateEvent;
    type GesturePinchEndEvent = NestedGesturePinchEndEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;

    type TouchDownEvent = NestedTouchPositionEvent;
    type TouchUpEvent = NestedTouchUpEvent;
    type TouchMotionEvent = NestedTouchPositionEvent;
    type TouchCancelEvent = NestedTouchCancelEvent;
    type TouchFrameEvent = NestedTouchFrameEvent;

    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;

    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}

/// High-level event translated from a `winit::event::WindowEvent` for the nested backend.
#[derive(Debug)]
pub enum NestedEvent {
    /// Host window physical dimensions changed.
    Resized {
        /// New physical width in pixels.
        width: u32,
        /// New physical height in pixels.
        height: u32,
    },
    /// Host window DPI scale factor changed (`WindowEvent::ScaleFactorChanged`).
    ScaleFactorChanged {
        /// New host scale factor reported by `winit` (e.g. `1.0`, `1.25`, `1.5`, `2.0`).
        scale_factor: f64,
    },
    /// Host window close button or WM close signal was triggered.
    CloseRequested,
    /// Host requested a repaint.
    RedrawRequested,
    /// Host window keyboard focus changed.
    FocusChanged(bool),
    /// Translated input event ready for [`KylverState::handle_input_event`].
    Input(InputEvent<NestedInputBackend>),
}

/// Converts a `winit` host window `scale_factor` (`f64`) into a sanitized compositor fractional
/// `scale_120` numerator in `60..=480` (`0.5x..=4.0x`), defaulting to `120` (`1.0x`) for
/// non-finite or non-positive values.
#[must_use]
pub fn scale_factor_to_scale_120(scale_factor: f64) -> u32 {
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return 120;
    }
    (scale_factor * 120.0).round().clamp(60.0, 480.0) as u32
}

/// Outcome returned by [`apply_nested_event`] describing side effects for the nested event loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NestedEventOutcome {
    /// Whether the nested compositor should render a fresh frame.
    pub needs_redraw: bool,
    /// Clamped non-zero `(width, height)` if the host window was resized and the `wgpu::Surface`
    /// must be reconfigured.
    pub resized: Option<(u32, u32)>,
    /// New fractional `scale_120` numerator when the host window's DPI scale factor changed.
    pub scale_120_changed: Option<u32>,
    /// Updated SSD cursor icon when pointer hover transitioned over window chrome.
    pub ssd_cursor_icon: Option<SsdCursorIcon>,
    /// `true` when the event (press or matching release) was consumed by in-compositor SSD chrome
    /// rather than forwarded to a Wayland/X11 client surface.
    pub ssd_consumed: bool,
    /// `true` when this input event woke the nested backend out of simulated DPMS off.
    pub dpms_woken: bool,
    /// `true` when this key press or matching release was swallowed by locked DPMS wake-key
    /// hygiene rather than forwarded to clients.
    pub wake_key_swallowed: bool,
}

/// Pure render plan for simulated DPMS parity in the nested `winit` backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NestedDpmsRenderAction {
    /// DPMS is powered on: run normal Stage B scene compositing when dirty.
    RenderScene,
    /// DPMS is powered off and the solid-black standby frame has not yet been presented (or needs
    /// repaint after resize/expose): clear the swapchain to opaque black without compositing.
    RenderBlackClear,
    /// DPMS is powered off and the solid-black frame is already displayed: pause all scene
    /// redraws until wake-on-input or a forced resize/expose repaint.
    PauseRedraw,
}

/// Computes the deterministic nested backend render action from `dpms_on`, whether the solid-black
/// DPMS standby frame has already been presented (`black_presented`), and whether a resize/expose
/// requires repainting the black standby surface (`force_repaint`).
#[must_use]
pub const fn plan_nested_dpms_render(
    dpms_on: bool,
    black_presented: bool,
    force_repaint: bool,
) -> NestedDpmsRenderAction {
    if dpms_on {
        NestedDpmsRenderAction::RenderScene
    } else if !black_presented || force_repaint {
        NestedDpmsRenderAction::RenderBlackClear
    } else {
        NestedDpmsRenderAction::PauseRedraw
    }
}

/// Tracks pointer button codes consumed on press by in-compositor SSD chrome so their matching
/// releases are also consumed (ending any active SSD grab and refreshing hover) instead of leaking
/// unmatched `wl_pointer::button(Released)` events to Wayland clients.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SsdButtonTracker {
    consumed_buttons: Vec<u32>,
}

impl SsdButtonTracker {
    /// Creates an empty [`SsdButtonTracker`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            consumed_buttons: Vec::new(),
        }
    }

    /// Records `button_code` as consumed by SSD chrome on press.
    pub fn record_consumed(&mut self, button_code: u32) {
        if !self.consumed_buttons.contains(&button_code) {
            self.consumed_buttons.push(button_code);
        }
    }

    /// Removes and returns `true` if `button_code` was previously consumed on press by SSD chrome.
    pub fn take_consumed(&mut self, button_code: u32) -> bool {
        if let Some(pos) = self
            .consumed_buttons
            .iter()
            .position(|&code| code == button_code)
        {
            let _ = self.consumed_buttons.swap_remove(pos);
            true
        } else {
            false
        }
    }

    /// Clears all tracked SSD-consumed button codes (e.g. when the host window loses focus).
    pub fn clear(&mut self) {
        self.consumed_buttons.clear();
    }

    /// Returns `true` when no SSD-consumed buttons are currently held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.consumed_buttons.is_empty()
    }
}

/// Non-optimal surface acquisition outcomes returned by `wgpu::Surface::get_current_texture()`
/// (`wgpu` [`wgpu::CurrentSurfaceTexture`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceAcquireIssue {
    /// A texture was acquired, but the swapchain is suboptimal and should be reconfigured after
    /// presenting.
    Suboptimal,
    /// Swapchain configuration is outdated (`CurrentSurfaceTexture::Outdated`).
    Outdated,
    /// Surface was lost (`CurrentSurfaceTexture::Lost`).
    Lost,
    /// Surface acquisition timed out (`CurrentSurfaceTexture::Timeout`).
    Timeout,
    /// Window is occluded or minimized (`CurrentSurfaceTexture::Occluded`).
    Occluded,
    /// Validation error occurred during surface acquisition (`CurrentSurfaceTexture::Validation`).
    Validation,
}

/// Recovery action selected when acquiring the next `wgpu::SurfaceTexture` reports a
/// [`SurfaceAcquireIssue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceAcquireAction {
    /// Reconfigure the existing `wgpu::Surface` (`Outdated` or `Suboptimal`).
    Reconfigure,
    /// Recreate and reconfigure the `wgpu::Surface` on the active device (`Lost` when the device
    /// is still healthy).
    RecreateSurface,
    /// Skip this frame without tearing down the surface or GPU context (`Timeout` or `Occluded`).
    SkipFrame,
    /// Trigger full Stage B `GPU_LOST` recovery (when the device is lost or `Validation` fails).
    TriggerGpuLost,
}

/// Stateful tracker for `wgpu::Surface` acquire failures and recovery transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SurfaceRecoveryState {
    consecutive_skips: u32,
    reconfigure_count: u64,
    surface_recreate_count: u64,
    gpu_reset_count: u64,
    pending_reconfigure: bool,
    pending_surface_recreate: bool,
    pending_gpu_lost: bool,
}

impl SurfaceRecoveryState {
    /// Creates a clean [`SurfaceRecoveryState`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            consecutive_skips: 0,
            reconfigure_count: 0,
            surface_recreate_count: 0,
            gpu_reset_count: 0,
            pending_reconfigure: false,
            pending_surface_recreate: false,
            pending_gpu_lost: false,
        }
    }

    /// Records a clean `CurrentSurfaceTexture::Success` acquisition.
    pub const fn record_acquire_ok(&mut self) {
        self.consecutive_skips = 0;
        self.pending_reconfigure = false;
        self.pending_surface_recreate = false;
    }

    /// Classifies `issue` (given `device_lost`), updates recovery counters/flags, and returns the
    /// [`SurfaceAcquireAction`] the frame loop should execute.
    pub const fn record_acquire_issue(
        &mut self,
        issue: SurfaceAcquireIssue,
        device_lost: bool,
    ) -> SurfaceAcquireAction {
        let action = classify_surface_issue(issue, device_lost);
        match action {
            SurfaceAcquireAction::Reconfigure => {
                self.consecutive_skips = 0;
                self.pending_reconfigure = true;
            }
            SurfaceAcquireAction::RecreateSurface => {
                self.consecutive_skips = 0;
                self.pending_surface_recreate = true;
            }
            SurfaceAcquireAction::SkipFrame => {
                self.consecutive_skips = self.consecutive_skips.saturating_add(1);
            }
            SurfaceAcquireAction::TriggerGpuLost => {
                self.consecutive_skips = 0;
                self.pending_gpu_lost = true;
            }
        }
        action
    }

    /// Marks a surface reconfigure pass complete.
    pub const fn record_reconfigured(&mut self) {
        self.pending_reconfigure = false;
        self.reconfigure_count = self.reconfigure_count.saturating_add(1);
    }

    /// Marks a surface recreation pass complete.
    pub const fn record_surface_recreated(&mut self) {
        self.pending_surface_recreate = false;
        self.pending_reconfigure = false;
        self.surface_recreate_count = self.surface_recreate_count.saturating_add(1);
    }

    /// Marks a full `GPU_LOST` recovery pass complete.
    pub const fn record_gpu_reset(&mut self) {
        self.consecutive_skips = 0;
        self.pending_reconfigure = false;
        self.pending_surface_recreate = false;
        self.pending_gpu_lost = false;
        self.gpu_reset_count = self.gpu_reset_count.saturating_add(1);
    }

    /// Returns whether a surface reconfigure is currently pending.
    #[must_use]
    pub const fn pending_reconfigure(&self) -> bool {
        self.pending_reconfigure
    }

    /// Returns whether a surface recreation is currently pending.
    #[must_use]
    pub const fn pending_surface_recreate(&self) -> bool {
        self.pending_surface_recreate
    }

    /// Returns whether a `GPU_LOST` reset is currently pending.
    #[must_use]
    pub const fn pending_gpu_lost(&self) -> bool {
        self.pending_gpu_lost
    }

    /// Returns the number of consecutive skipped timeout/occluded frames since the last success.
    #[must_use]
    pub const fn consecutive_skips(&self) -> u32 {
        self.consecutive_skips
    }

    /// Returns the total number of surface reconfigurations performed.
    #[must_use]
    pub const fn reconfigure_count(&self) -> u64 {
        self.reconfigure_count
    }

    /// Returns the total number of surface recreations performed without full device reset.
    #[must_use]
    pub const fn surface_recreate_count(&self) -> u64 {
        self.surface_recreate_count
    }

    /// Returns the total number of completed `GPU_LOST` recoveries.
    #[must_use]
    pub const fn gpu_reset_count(&self) -> u64 {
        self.gpu_reset_count
    }
}

/// Classifies a [`SurfaceAcquireIssue`] into its deterministic nested-backend recovery action.
#[must_use]
pub const fn classify_surface_issue(
    issue: SurfaceAcquireIssue,
    device_lost: bool,
) -> SurfaceAcquireAction {
    if device_lost {
        return SurfaceAcquireAction::TriggerGpuLost;
    }
    match issue {
        SurfaceAcquireIssue::Suboptimal | SurfaceAcquireIssue::Outdated => {
            SurfaceAcquireAction::Reconfigure
        }
        SurfaceAcquireIssue::Lost => SurfaceAcquireAction::RecreateSurface,
        SurfaceAcquireIssue::Timeout | SurfaceAcquireIssue::Occluded => {
            SurfaceAcquireAction::SkipFrame
        }
        SurfaceAcquireIssue::Validation => SurfaceAcquireAction::TriggerGpuLost,
    }
}

/// Builds a [`wgpu::SurfaceConfiguration`] for the nested `winit` presentation surface from its
/// [`wgpu::SurfaceCapabilities`] and physical pixel dimensions `(width, height)`.
///
/// Selection rules:
/// - **Format:** prefers linear `Bgra8Unorm`, then `Rgba8Unorm`, then the first advertised format.
/// - **Present mode:** prefers `Fifo`, then `Mailbox`, then the first advertised mode (falling
///   back to `Fifo` if empty).
/// - **Usage:** always includes `RENDER_ATTACHMENT`, and adds `COPY_SRC` when advertised by
///   `surface_caps.usages`.
/// - **Alpha mode:** prefers `Opaque`, then `Auto`, then the first advertised alpha mode (falling
///   back to `Auto` if empty).
/// - **Dimensions:** clamped to at least `1×1` so minimized/zero-size events never panic
///   `wgpu::Surface::configure`.
///
/// # Errors
/// Returns [`GpuError::SurfacePresent`] if `surface_caps.formats` is empty.
pub fn build_nested_surface_config(
    surface_caps: &wgpu::SurfaceCapabilities,
    width: u32,
    height: u32,
) -> Result<wgpu::SurfaceConfiguration, GpuError> {
    if surface_caps.formats.is_empty() {
        return Err(GpuError::SurfacePresent(
            "wgpu surface reported no supported texture formats".to_owned(),
        ));
    }

    let format = [
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Rgba8Unorm,
    ]
    .into_iter()
    .find(|candidate| surface_caps.formats.contains(candidate))
    .unwrap_or(surface_caps.formats[0]);

    let present_mode = [wgpu::PresentMode::Fifo, wgpu::PresentMode::Mailbox]
        .into_iter()
        .find(|candidate| surface_caps.present_modes.contains(candidate))
        .or_else(|| surface_caps.present_modes.first().copied())
        .unwrap_or(wgpu::PresentMode::Fifo);

    let mut usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
    if surface_caps.usages.contains(wgpu::TextureUsages::COPY_SRC) {
        usage |= wgpu::TextureUsages::COPY_SRC;
    }

    let alpha_mode = [
        wgpu::CompositeAlphaMode::Opaque,
        wgpu::CompositeAlphaMode::Auto,
    ]
    .into_iter()
    .find(|candidate| surface_caps.alpha_modes.contains(candidate))
    .or_else(|| surface_caps.alpha_modes.first().copied())
    .unwrap_or(wgpu::CompositeAlphaMode::Auto);

    Ok(wgpu::SurfaceConfiguration {
        usage,
        format,
        color_space: wgpu::SurfaceColorSpace::Auto,
        width: width.max(1),
        height: height.max(1),
        present_mode,
        desired_maximum_frame_latency: 2,
        alpha_mode,
        view_formats: Vec::new(),
    })
}

/// Converts an Xorg button number (`1=Left`, `2=Middle`, `3=Right`, `8+=BTN_SIDE..`) to the
/// corresponding Linux evdev/libinput button code (matching `xf86-input-libinput`).
#[must_use]
pub const fn xorg_mouse_to_libinput(xorg: u32) -> u32 {
    match xorg {
        0 => 0,
        1 => BTN_LEFT,
        2 => BTN_MIDDLE,
        3 => BTN_RIGHT,
        _ => xorg.saturating_sub(8).saturating_add(0x113),
    }
}

/// Maps a `winit` [`MouseButton`] to its Linux evdev button code (`BTN_LEFT`, `BTN_RIGHT`,
/// `BTN_MIDDLE`, etc.), applying Xorg-to-libinput translation for `MouseButton::Other` on X11.
#[must_use]
pub const fn map_mouse_button(button: MouseButton, is_x11: bool) -> u32 {
    match button {
        MouseButton::Left => BTN_LEFT,
        MouseButton::Right => BTN_RIGHT,
        MouseButton::Middle => BTN_MIDDLE,
        MouseButton::Forward => BTN_FORWARD,
        MouseButton::Back => BTN_BACK,
        MouseButton::Other(code) => {
            if is_x11 {
                xorg_mouse_to_libinput(code as u32)
            } else {
                code as u32
            }
        }
    }
}

/// Maps a `winit` [`PhysicalKey`] to its Linux evdev scancode (before the `+ 8` XKB offset).
///
/// Returns `None` for [`NativeKeyCode::Unidentified`] or non-Linux native keycodes that have no
/// evdev mapping.
#[must_use]
pub fn map_physical_key_scancode(key: PhysicalKey) -> Option<u32> {
    if matches!(key, PhysicalKey::Unidentified(NativeKeyCode::Unidentified)) {
        return None;
    }
    key.to_scancode()
}

/// Maps an [`SsdCursorIcon`] to the corresponding host `winit` [`CursorIcon`].
#[must_use]
pub const fn map_ssd_cursor_icon(icon: SsdCursorIcon) -> CursorIcon {
    match icon {
        SsdCursorIcon::Default => CursorIcon::Default,
        SsdCursorIcon::Grab => CursorIcon::Grab,
        SsdCursorIcon::Pointer => CursorIcon::Pointer,
        SsdCursorIcon::ResizeN => CursorIcon::NResize,
        SsdCursorIcon::ResizeS => CursorIcon::SResize,
        SsdCursorIcon::ResizeE => CursorIcon::EResize,
        SsdCursorIcon::ResizeW => CursorIcon::WResize,
        SsdCursorIcon::ResizeNE => CursorIcon::NeResize,
        SsdCursorIcon::ResizeNW => CursorIcon::NwResize,
        SsdCursorIcon::ResizeSE => CursorIcon::SeResize,
        SsdCursorIcon::ResizeSW => CursorIcon::SwResize,
    }
}

const fn map_element_state_to_key(state: ElementState) -> KeyState {
    match state {
        ElementState::Pressed => KeyState::Pressed,
        ElementState::Released => KeyState::Released,
    }
}

const fn map_element_state_to_button(state: ElementState) -> ButtonState {
    match state {
        ElementState::Pressed => ButtonState::Pressed,
        ElementState::Released => ButtonState::Released,
    }
}

/// Maps a `winit` touch finger identifier (`u64`) to a Smithay [`TouchSlot`].
#[must_use]
pub fn winit_touch_id_to_slot(id: u64) -> TouchSlot {
    TouchSlot::from(Some((id & (u32::MAX as u64)) as u32))
}

/// Stateful, display-independent adapter translating `winit::event::WindowEvent`s into
/// [`NestedEvent`]s suitable for [`KylverState::handle_input_event`].
#[derive(Debug, Clone)]
pub struct NestedInputAdapter {
    window_width: u32,
    window_height: u32,
    is_x11: bool,
    key_counter: u32,
    pinch_scale: f64,
    pinch_active: bool,
}

impl NestedInputAdapter {
    /// Creates a new [`NestedInputAdapter`] initialized with the window's physical `(width,
    /// height)` and host windowing protocol flag (`is_x11`).
    #[must_use]
    pub const fn new(width: u32, height: u32, is_x11: bool) -> Self {
        Self {
            window_width: width,
            window_height: height,
            is_x11,
            key_counter: 0,
            pinch_scale: 1.0,
            pinch_active: false,
        }
    }

    /// Updates the tracked physical window dimensions used to normalize pointer coordinates.
    pub const fn set_window_size(&mut self, width: u32, height: u32) {
        self.window_width = width;
        self.window_height = height;
    }

    /// Returns the currently tracked `(width, height)` in physical pixels.
    #[must_use]
    pub const fn window_size(&self) -> (u32, u32) {
        (self.window_width, self.window_height)
    }

    /// Returns the number of currently held physical keys tracked by this adapter.
    #[must_use]
    pub const fn pressed_key_count(&self) -> u32 {
        self.key_counter
    }

    /// Translates a live `winit` [`WindowEvent`] into a [`NestedEvent`] at microsecond timestamp
    /// `time_us`.
    pub fn translate_window_event(
        &mut self,
        event: &WindowEvent,
        time_us: u64,
    ) -> Option<NestedEvent> {
        match event {
            WindowEvent::Resized(size) => Some(self.translate_resize(size.width, size.height)),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                Some(self.translate_scale_factor_changed(*scale_factor))
            }
            WindowEvent::RedrawRequested => Some(NestedEvent::RedrawRequested),
            WindowEvent::CloseRequested => Some(NestedEvent::CloseRequested),
            WindowEvent::Focused(focused) => {
                if !*focused {
                    self.pinch_scale = 1.0;
                    self.pinch_active = false;
                }
                Some(NestedEvent::FocusChanged(*focused))
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => self.translate_keyboard_input(
                event.physical_key,
                event.state,
                event.repeat,
                *is_synthetic,
                time_us,
            ),
            WindowEvent::CursorMoved { position, .. } => {
                Some(self.translate_cursor_moved(*position, time_us))
            }
            WindowEvent::MouseInput { state, button, .. } => {
                Some(self.translate_mouse_button(*button, *state, time_us))
            }
            WindowEvent::MouseWheel { delta, .. } => {
                Some(self.translate_mouse_wheel(*delta, time_us))
            }
            WindowEvent::Touch(touch) => Some(self.translate_touch(*touch, time_us)),
            WindowEvent::PinchGesture { delta, phase, .. } => {
                Some(self.translate_pinch_gesture(*delta, *phase, time_us))
            }
            _ => None,
        }
    }

    /// Translates a host window resize into [`NestedEvent::Resized`], updating tracked window
    /// dimensions.
    pub const fn translate_resize(&mut self, width: u32, height: u32) -> NestedEvent {
        self.window_width = width;
        self.window_height = height;
        NestedEvent::Resized { width, height }
    }

    /// Translates a host DPI scale factor change into [`NestedEvent::ScaleFactorChanged`].
    #[must_use]
    pub const fn translate_scale_factor_changed(&self, scale_factor: f64) -> NestedEvent {
        NestedEvent::ScaleFactorChanged { scale_factor }
    }

    /// Translates a keyboard key press/release into [`NestedEvent::Input`], ignoring key repeats,
    /// synthetic presses, and unmapped physical keys.
    ///
    /// Synthetic [`ElementState::Released`] events (emitted by `winit` when the host window loses
    /// focus, e.g. on host `Alt+Tab`) are forwarded so held modifiers (`Alt`/`Super`) release
    /// cleanly and [`Self::pressed_key_count`] decrements accurately.
    pub fn translate_keyboard_input(
        &mut self,
        physical_key: PhysicalKey,
        state: ElementState,
        repeat: bool,
        is_synthetic: bool,
        time_us: u64,
    ) -> Option<NestedEvent> {
        if (is_synthetic && state == ElementState::Pressed) || repeat {
            return None;
        }
        let scancode = map_physical_key_scancode(physical_key)?;
        match state {
            ElementState::Pressed => {
                self.key_counter = self.key_counter.saturating_add(1);
            }
            ElementState::Released => {
                self.key_counter = self.key_counter.saturating_sub(1);
            }
        }
        Some(NestedEvent::Input(InputEvent::Keyboard {
            event: NestedKeyboardEvent {
                time_us,
                scancode,
                count: self.key_counter,
                state: map_element_state_to_key(state),
            },
        }))
    }

    /// Translates a `winit` cursor position into [`InputEvent::PointerMotionAbsolute`].
    #[must_use]
    pub fn translate_cursor_moved(
        &self,
        position: PhysicalPosition<f64>,
        time_us: u64,
    ) -> NestedEvent {
        let normalized_x = if self.window_width > 0 {
            position.x / f64::from(self.window_width)
        } else {
            0.0
        };
        let normalized_y = if self.window_height > 0 {
            position.y / f64::from(self.window_height)
        } else {
            0.0
        };
        NestedEvent::Input(InputEvent::PointerMotionAbsolute {
            event: NestedPointerMotionAbsoluteEvent {
                time_us,
                normalized_x,
                normalized_y,
                phys_x: position.x,
                phys_y: position.y,
            },
        })
    }

    /// Translates a `winit` mouse button event into [`InputEvent::PointerButton`].
    #[must_use]
    pub fn translate_mouse_button(
        &self,
        button: MouseButton,
        state: ElementState,
        time_us: u64,
    ) -> NestedEvent {
        NestedEvent::Input(InputEvent::PointerButton {
            event: NestedPointerButtonEvent {
                time_us,
                button_code: map_mouse_button(button, self.is_x11),
                state: map_element_state_to_button(state),
            },
        })
    }

    /// Translates a `winit` scroll wheel / touchpad delta into [`InputEvent::PointerAxis`].
    #[must_use]
    pub const fn translate_mouse_wheel(
        &self,
        delta: MouseScrollDelta,
        time_us: u64,
    ) -> NestedEvent {
        NestedEvent::Input(InputEvent::PointerAxis {
            event: NestedPointerAxisEvent { time_us, delta },
        })
    }

    /// Translates a `winit` [`Touch`] event (`Started`, `Moved`, `Ended`, `Cancelled`) into the
    /// corresponding [`InputEvent::TouchDown`] / [`InputEvent::TouchMotion`] /
    /// [`InputEvent::TouchUp`] / [`InputEvent::TouchCancel`] event.
    #[must_use]
    pub fn translate_touch(&self, touch: Touch, time_us: u64) -> NestedEvent {
        self.translate_touch_parts(touch.id, touch.phase, touch.location, time_us)
    }

    /// Translates raw touch components `(id, phase, location, time_us)` into a [`NestedEvent`]
    /// (usable both from live `winit::event::WindowEvent::Touch` and deterministic unit tests).
    #[must_use]
    pub fn translate_touch_parts(
        &self,
        id: u64,
        phase: TouchPhase,
        location: PhysicalPosition<f64>,
        time_us: u64,
    ) -> NestedEvent {
        let slot = winit_touch_id_to_slot(id);
        let phys_x = if location.x.is_finite() {
            location.x
        } else {
            0.0
        };
        let phys_y = if location.y.is_finite() {
            location.y
        } else {
            0.0
        };
        let normalized_x = if self.window_width > 0 {
            (phys_x / f64::from(self.window_width)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let normalized_y = if self.window_height > 0 {
            (phys_y / f64::from(self.window_height)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        match phase {
            TouchPhase::Started => NestedEvent::Input(InputEvent::TouchDown {
                event: NestedTouchPositionEvent {
                    time_us,
                    slot,
                    normalized_x,
                    normalized_y,
                    phys_x,
                    phys_y,
                },
            }),
            TouchPhase::Moved => NestedEvent::Input(InputEvent::TouchMotion {
                event: NestedTouchPositionEvent {
                    time_us,
                    slot,
                    normalized_x,
                    normalized_y,
                    phys_x,
                    phys_y,
                },
            }),
            TouchPhase::Ended => NestedEvent::Input(InputEvent::TouchUp {
                event: NestedTouchUpEvent { time_us, slot },
            }),
            TouchPhase::Cancelled => NestedEvent::Input(InputEvent::TouchCancel {
                event: NestedTouchCancelEvent { time_us, slot },
            }),
        }
    }

    /// Translates a `winit` `WindowEvent::PinchGesture` (`delta`, `phase`) into the corresponding
    /// [`InputEvent::GesturePinchBegin`] / [`InputEvent::GesturePinchUpdate`] /
    /// [`InputEvent::GesturePinchEnd`] event, accumulating `delta` into a strictly positive
    /// Wayland pinch scale factor (`0.01..=100.0`) and guarding against `NaN`/infinite deltas.
    #[must_use]
    pub fn translate_pinch_gesture(
        &mut self,
        delta: f64,
        phase: TouchPhase,
        time_us: u64,
    ) -> NestedEvent {
        match phase {
            TouchPhase::Started => {
                self.pinch_scale = 1.0;
                self.pinch_active = true;
                NestedEvent::Input(InputEvent::GesturePinchBegin {
                    event: NestedGesturePinchBeginEvent {
                        time_us,
                        fingers: 2,
                    },
                })
            }
            TouchPhase::Moved => {
                if !self.pinch_active {
                    self.pinch_scale = 1.0;
                    self.pinch_active = true;
                }
                if delta.is_finite() {
                    self.pinch_scale = (self.pinch_scale + delta).clamp(0.01, 100.0);
                }
                NestedEvent::Input(InputEvent::GesturePinchUpdate {
                    event: NestedGesturePinchUpdateEvent {
                        time_us,
                        scale: self.pinch_scale,
                    },
                })
            }
            TouchPhase::Ended => {
                self.pinch_scale = 1.0;
                self.pinch_active = false;
                NestedEvent::Input(InputEvent::GesturePinchEnd {
                    event: NestedGesturePinchEndEvent {
                        time_us,
                        cancelled: false,
                    },
                })
            }
            TouchPhase::Cancelled => {
                self.pinch_scale = 1.0;
                self.pinch_active = false;
                NestedEvent::Input(InputEvent::GesturePinchEnd {
                    event: NestedGesturePinchEndEvent {
                        time_us,
                        cancelled: true,
                    },
                })
            }
        }
    }
}

/// Updates `ssd_hover` against `state`'s current logical pointer coordinates and returns the new
/// [`SsdCursorIcon`] if the hovered SSD chrome zone changed.
fn refresh_ssd_hover(
    state: &KylverState,
    ssd_hover: &mut SsdHoverState,
    ssd_policy: SsdNegotiationPolicy,
) -> Option<SsdCursorIcon> {
    let hover_changed = if is_ssd_pointer_obstructed(state) {
        ssd_hover.clear()
    } else {
        let px = state.pointer_location.x as f32;
        let py = state.pointer_location.y as f32;
        ssd_hover.update_from_pointer_with_policy(state, px, py, ssd_policy)
    };
    hover_changed.then(|| ssd_hover.cursor_icon())
}

/// Applies a fractional `scale_120` numerator (`60..=480`) to the nested primary output in
/// [`KylverState`], updating Wayland `wl_output`, `wp_fractional_scale_v1`, XWayland DPI, shell
/// panel configure events, and logical output geometry when the scale changed.
fn apply_nested_scale_120(state: &mut KylverState, scale_120: u32) -> bool {
    let clamped = scale_120.clamp(60, 480);
    let Some(primary_id) = state.primary_output().map(|o| o.id) else {
        return false;
    };
    let Some(mut next) = state.outputs.get(primary_id).map(|o| o.info.clone()) else {
        return false;
    };
    if next.scale_120 == clamped {
        return false;
    }
    next.scale_120 = clamped;
    if let Err(err) = state.reconfigure_output(primary_id, next) {
        warn!(error = %err, scale_120 = clamped, "failed to update nested output scale_120");
        return false;
    }
    true
}

/// Builds the live Stage B [`OutputRenderTargetSpec`] for the nested `wgpu::Surface` frame pass,
/// propagating the primary output's real fractional `scale_120`, quarter-turn `transform`,
/// logical bounding rectangle, mirror source, and shader Night Light `color_matrix`.
///
/// If the host `winit` swapchain's `physical_size` momentarily differs from the output's stored
/// mode dimensions (e.g. during an asynchronous WM resize), the logical size is derived from
/// `physical_size`, `scale_120`, and `transform` so rendering never mismatches the surface target.
#[must_use]
pub fn build_nested_output_render_spec(
    state: &KylverState,
    physical_size: (u32, u32),
) -> OutputRenderTargetSpec {
    let clamped_phys = (physical_size.0.max(1), physical_size.1.max(1));
    let Some(primary) = state.primary_output() else {
        let output_id = state.core.focused_output();
        let color_plan = state.resolve_output_color_policy_for_night_light(output_id, false);
        let mut spec = OutputRenderTargetSpec::unscaled(output_id, clamped_phys);
        spec.color_matrix = color_plan.shader_ctm.map(|ctm| ctm.to_f32_array());
        return spec;
    };

    let output_id = primary.id;
    let scale_120 = primary.info.scale_120.clamp(60, 480);
    let scale = f32::from(u16::try_from(scale_120).unwrap_or(120)) / 120.0;
    let transform_turns = primary.info.transform % 4;
    let transform = OutputTransform::from_quarter_turns(transform_turns);
    let logical_rect = if clamped_phys == (primary.info.width, primary.info.height) {
        primary.logical_rect
    } else {
        let derived =
            logical_output_size(clamped_phys.0, clamped_phys.1, scale_120, transform_turns);
        Rect::new(
            primary.logical_rect.x,
            primary.logical_rect.y,
            derived.width.max(1) as f32,
            derived.height.max(1) as f32,
        )
    };
    let color_plan = state.resolve_output_color_policy_for_night_light(output_id, false);

    OutputRenderTargetSpec {
        output_id,
        logical_rect,
        physical_size: clamped_phys,
        scale,
        transform,
        mirror_source: primary.mirror_of,
        color_matrix: color_plan.shader_ctm.map(|ctm| ctm.to_f32_array()),
    }
}

/// Applies a translated [`NestedEvent`] to [`KylverState`], [`SsdHoverState`], and
/// [`SsdButtonTracker`], routing SSD hover updates and pointer chrome actions while keeping
/// press/release pairs symmetric and respecting active grabs, `Mod+Drag`, popups, and obstructing
/// shell panels.
///
/// For stateful DPMS wake-keystroke grace and matching key-release suppression across multiple
/// events, use [`apply_nested_event_with_dpms`].
pub fn apply_nested_event(
    event: NestedEvent,
    state: &mut KylverState,
    ssd_hover: &mut SsdHoverState,
    ssd_buttons: &mut SsdButtonTracker,
    ssd_policy: SsdNegotiationPolicy,
) -> NestedEventOutcome {
    let mut dpms = DpmsController::new();
    apply_nested_event_with_dpms(
        event,
        state,
        ssd_hover,
        ssd_buttons,
        ssd_policy,
        &mut dpms,
        Instant::now(),
    )
}

/// Applies a translated [`NestedEvent`] using a persistent [`DpmsController`] and monotonic
/// timestamp `now`, mirroring the bare-metal DRM backend's DPMS wake-on-input, non-waking
/// `KeyState::Released`/`ButtonState::Released` handling, locked `150 ms` wake-keystroke grace,
/// and matching wake-key release suppression.
pub fn apply_nested_event_with_dpms(
    event: NestedEvent,
    state: &mut KylverState,
    ssd_hover: &mut SsdHoverState,
    ssd_buttons: &mut SsdButtonTracker,
    ssd_policy: SsdNegotiationPolicy,
    dpms: &mut DpmsController,
    now: Instant,
) -> NestedEventOutcome {
    let mut outcome = NestedEventOutcome::default();

    match event {
        NestedEvent::CloseRequested => {
            state.should_quit = true;
        }
        NestedEvent::Resized { width, height } => {
            let clamped_w = width.max(1);
            let clamped_h = height.max(1);
            let phys_w = i32::try_from(clamped_w).unwrap_or(i32::MAX);
            let phys_h = i32::try_from(clamped_h).unwrap_or(i32::MAX);
            state.resize_output(Size::new(phys_w, phys_h));
            outcome.resized = Some((clamped_w, clamped_h));
            outcome.needs_redraw = true;
        }
        NestedEvent::ScaleFactorChanged { scale_factor } => {
            let scale_120 = scale_factor_to_scale_120(scale_factor);
            let _ = apply_nested_scale_120(state, scale_120);
            outcome.scale_120_changed = Some(scale_120);
            outcome.needs_redraw = true;
        }
        NestedEvent::RedrawRequested => {
            outcome.needs_redraw = true;
        }
        NestedEvent::FocusChanged(focused) => {
            if !focused {
                state.handle_pinch_end(true, state.elapsed_ms());
                state.clear_suppressed_keys();
                ssd_buttons.clear();
                dpms.clear_wake_key_swallow();
                if ssd_hover.clear() {
                    outcome.needs_redraw = true;
                    outcome.ssd_cursor_icon = Some(SsdCursorIcon::Default);
                }
            }
        }
        NestedEvent::Input(input) => {
            let non_shift_mod = state.modifiers.ctrl || state.modifiers.alt || state.modifiers.logo;
            let (wake_kind, key_info, is_release) = match &input {
                InputEvent::Keyboard { event } => {
                    let raw_keycode = event.key_code().raw();
                    let key_state = event.state();
                    let (evdev_kind, is_printable) =
                        classify_evdev_key_wake(event.scancode(), non_shift_mod);
                    let wake_kind = match key_state {
                        KeyState::Pressed => evdev_kind,
                        KeyState::Released => InputWakeKind::Other,
                    };
                    (
                        wake_kind,
                        Some((raw_keycode, key_state, is_printable)),
                        key_state == KeyState::Released,
                    )
                }
                InputEvent::PointerButton { event } => {
                    let btn_state = event.state();
                    let wake_kind = match btn_state {
                        ButtonState::Pressed => InputWakeKind::Pointer,
                        ButtonState::Released => InputWakeKind::Other,
                    };
                    (wake_kind, None, btn_state == ButtonState::Released)
                }
                InputEvent::PointerMotionAbsolute { .. }
                | InputEvent::PointerAxis { .. }
                | InputEvent::GesturePinchBegin { .. } => (InputWakeKind::Pointer, None, false),
                InputEvent::TouchDown { .. } => (InputWakeKind::Touch, None, false),
                InputEvent::TouchMotion { .. } | InputEvent::GesturePinchUpdate { .. } => {
                    (InputWakeKind::Other, None, false)
                }
                InputEvent::TouchUp { .. }
                | InputEvent::TouchCancel { .. }
                | InputEvent::TouchFrame { .. }
                | InputEvent::GesturePinchEnd { .. } => (InputWakeKind::Other, None, true),
                _ => (InputWakeKind::Other, None, false),
            };

            // Swallow the matching `KeyState::Released` of a previously swallowed locked wake key.
            if let Some((raw_keycode, KeyState::Released, _)) = key_info
                && dpms.take_swallowed_wake_keycode(raw_keycode)
            {
                outcome.wake_key_swallowed = true;
                return outcome;
            }

            if !state.core.is_dpms_on() {
                if should_wake_on_input(wake_kind) {
                    state.dispatch(Action::SetDpms(DpmsMode::On));
                    let _ = dpms.apply_mode(DpmsMode::On, now);
                    dpms.record_wake(now, state.core.is_locked());
                    outcome.dpms_woken = true;
                    outcome.needs_redraw = true;
                } else {
                    // Never wake DPMS on `KeyState::Released`, `ButtonState::Released`, or
                    // non-wake hardware keys (`KEY_POWER`). Still forward non-swallowed releases
                    // so held modifiers/buttons/touches/gestures release cleanly without triggering
                    // a redraw.
                    if is_release {
                        match input {
                            InputEvent::PointerButton { event } => {
                                let button_code = event.button_code();
                                if ssd_buttons.take_consumed(button_code) {
                                    outcome.ssd_consumed = true;
                                    if state.core.active_grab().is_some() {
                                        state.dispatch(Action::EndGrab);
                                    }
                                } else {
                                    state.handle_input_event::<NestedInputBackend>(
                                        InputEvent::PointerButton { event },
                                    );
                                }
                            }
                            InputEvent::TouchUp { event } => {
                                state.handle_input_event::<NestedInputBackend>(
                                    InputEvent::TouchUp { event },
                                );
                                state.handle_touch_frame();
                            }
                            other => {
                                state.handle_input_event::<NestedInputBackend>(other);
                            }
                        }
                    }
                    return outcome;
                }
            }

            // When waking while locked, consume the very first wake keystroke (unless an explicit
            // printable character arrived at or after `dpms_wake_grace`).
            if let Some((raw_keycode, KeyState::Pressed, is_printable)) = key_info
                && dpms.has_pending_wake_key_swallow()
                && dpms.evaluate_wake_key_press(
                    state.core.is_locked(),
                    is_printable,
                    now,
                    raw_keycode,
                )
            {
                outcome.wake_key_swallowed = true;
                return outcome;
            }

            outcome.needs_redraw = true;
            match input {
                InputEvent::PointerMotionAbsolute { .. } => {
                    state.handle_input_event::<NestedInputBackend>(input);
                    outcome.ssd_cursor_icon = refresh_ssd_hover(state, ssd_hover, ssd_policy);
                }
                InputEvent::PointerButton { event } => {
                    let button_code = event.button_code();
                    match event.state() {
                        ButtonState::Pressed => {
                            let mod_held = state.modifiers.alt || state.modifiers.logo;
                            if !mod_held && !is_ssd_pointer_obstructed(state) {
                                let px = state.pointer_location.x as f32;
                                let py = state.pointer_location.y as f32;
                                let is_left = button_code == BTN_LEFT;
                                if let SsdPointerOutcome::HandledAction {
                                    window_id,
                                    action,
                                    close_window,
                                    ..
                                } = route_ssd_button_press_with_policy(
                                    state, px, py, is_left, ssd_policy,
                                ) {
                                    ssd_buttons.record_consumed(button_code);
                                    outcome.ssd_consumed = true;
                                    if close_window {
                                        let _ = state.close_window(window_id);
                                    } else if let Some(act) = action {
                                        state.dispatch(act);
                                    }
                                    if state.core.active_grab().is_some() && ssd_hover.clear() {
                                        outcome.ssd_cursor_icon = Some(SsdCursorIcon::Default);
                                    }
                                    return outcome;
                                }
                            }
                        }
                        ButtonState::Released => {
                            if ssd_buttons.take_consumed(button_code) {
                                outcome.ssd_consumed = true;
                                if state.core.active_grab().is_some() {
                                    state.dispatch(Action::EndGrab);
                                }
                                outcome.ssd_cursor_icon =
                                    refresh_ssd_hover(state, ssd_hover, ssd_policy);
                                return outcome;
                            }
                        }
                    }
                    state.handle_input_event::<NestedInputBackend>(InputEvent::PointerButton {
                        event,
                    });
                }
                other @ (InputEvent::TouchDown { .. }
                | InputEvent::TouchMotion { .. }
                | InputEvent::TouchUp { .. }) => {
                    state.handle_input_event::<NestedInputBackend>(other);
                    state.handle_touch_frame();
                }
                other => {
                    state.handle_input_event::<NestedInputBackend>(other);
                }
            }
        }
    }

    outcome
}

/// Returns `true` when pointer interactions at `state.pointer_location` must bypass in-compositor
/// SSD chrome (active window grab, popup/DnD grab, obstructing above-window shell panel, active
/// `xdg_popup`, or X11 override-redirect popup).
fn is_ssd_pointer_obstructed(state: &KylverState) -> bool {
    if state.core.is_overview_active()
        || state.core.is_locked()
        || state.core.active_grab().is_some()
        || state.has_popup_grab()
        || state.dnd_active
        || state.has_active_pointer_constraint()
    {
        return true;
    }

    let px = state.pointer_location.x;
    let py = state.pointer_location.y;

    // 1. Visible shell panels layered above managed windows (`Overlay`, `Top`, `Bar`).
    //    `Background` and `Bottom` panels sit behind windows and must not block SSD chrome.
    if has_obstructing_panel_at(state, px, py) {
        return true;
    }

    // 2. Alive X11 override-redirect windows (menus, tooltips, dropdowns).
    if has_override_redirect_at(state, px, py) {
        return true;
    }

    // 3. Active native Wayland `xdg_popup` surfaces (peek before computing insets so popup-free
    //    frames incur zero allocations).
    for &win_id in state.core.window_order() {
        let Some(win) = state.core.window(win_id) else {
            continue;
        };
        if !state.core.is_workspace_visible(win.workspace) {
            continue;
        }
        let Some(ManagedWindow::Wayland(toplevel)) = state.windows.get(&win_id) else {
            continue;
        };
        let mut popups = PopupManager::popups_for_surface(toplevel.wl_surface()).peekable();
        if popups.peek().is_none() {
            continue;
        }
        let (pose, offset_x, offset_y) =
            state
                .reconciler
                .visual_pose_ref(win_id)
                .unwrap_or((&win.desired_pose, 0.0, 0.0));
        let mut pose_rect = pose.rect;
        pose_rect.x += offset_x;
        pose_rect.y += offset_y;
        let insets = crate::ssd_input::window_content_insets(
            state,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content_rect = insets.content_rect(pose_rect);
        let win_x = content_rect.x.round() as i32;
        let win_y = content_rect.y.round() as i32;
        for (popup, popup_loc) in popups {
            let geo = popup.geometry();
            let origin_x = f64::from(win_x + popup_loc.x);
            let origin_y = f64::from(win_y + popup_loc.y);
            if px >= origin_x
                && py >= origin_y
                && px < origin_x + f64::from(geo.size.w.max(1))
                && py < origin_y + f64::from(geo.size.h.max(1))
            {
                return true;
            }
        }
    }

    false
}

/// Probes a Linux DRM render node (`/dev/dri/renderD*`) matching `ctx` when running on hardware
/// Vulkan, returning `(path, st_rdev)` or `None` on software Vulkan / containers without DRM.
fn probe_nested_drm_render_node(ctx: &VulkanHostContext) -> Option<(PathBuf, u64)> {
    if ctx.capabilities().is_software_rasterizer {
        return None;
    }

    // 1. Prefer an explicit `DrmNodeId` match if `VulkanHostContext` was opened for a specific node.
    if let Some(preferred) = ctx.preferred_drm_node()
        && let Some(matched) = find_render_node_in_dir(Path::new("/dev/dri"), |rdev| {
            i64::from(rustix::fs::major(rdev)) == preferred.major
                && i64::from(rustix::fs::minor(rdev)) == preferred.minor
        })
    {
        return Some(matched);
    }

    // 2. Fast path: standard primary render node `/dev/dri/renderD128`.
    let default_node = PathBuf::from("/dev/dri/renderD128");
    if let Ok(meta) = std::fs::metadata(&default_node) {
        return Some((default_node, meta.rdev()));
    }

    // 3. Fallback: lowest-sorted `/dev/dri/renderD*` node present on the system.
    find_render_node_in_dir(Path::new("/dev/dri"), |_| true)
}

fn find_render_node_in_dir(dir: &Path, predicate: impl Fn(u64) -> bool) -> Option<(PathBuf, u64)> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut candidates: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("renderD"))
        })
        .collect();
    candidates.sort();

    for path in candidates {
        if let Ok(meta) = std::fs::metadata(&path) {
            let rdev = meta.rdev();
            if predicate(rdev) {
                return Some((path, rdev));
            }
        }
    }
    None
}

/// Synchronizes Vulkan-driven `zwp_linux_dmabuf_v1` against the active [`VulkanHostContext`]
/// (used on startup and after `GPU_LOST` recovery).
///
/// `wp_linux_drm_syncobj_manager_v1` is intentionally left unadvertised in the nested `winit`
/// backend because nested dev mode runs a `winit` event loop without DRM `calloop` acquire-point
/// blocker sources or `ExplicitSyncPool`.
fn sync_vulkan_protocols(state: &mut KylverState, ctx: &VulkanHostContext) -> bool {
    let render_node = probe_nested_drm_render_node(ctx);
    let render_node_rdev = render_node.as_ref().map(|(_, rdev)| *rdev);
    state.init_dmabuf_from_vulkan(ctx.drm_format_modifiers(), None, render_node_rdev)
}

/// Owned `wgpu::Surface<'static>` wrapper keeping configuration and clean teardown order explicit
/// during resize, surface invalidation, and `GPU_LOST` recovery.
struct NestedSurfaceHost {
    surface: Option<wgpu::Surface<'static>>,
    config: wgpu::SurfaceConfiguration,
}

impl NestedSurfaceHost {
    fn new(
        ctx: &VulkanHostContext,
        window: &Arc<Window>,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        let surface = ctx
            .wgpu_instance()
            .create_surface(Arc::clone(window))
            .map_err(|err| GpuError::SurfacePresent(format!("create_surface failed: {err}")))?;
        let caps = surface.get_capabilities(ctx.adapter());
        let config = build_nested_surface_config(&caps, width, height)?;
        surface.configure(ctx.device(), &config);
        Ok(Self {
            surface: Some(surface),
            config,
        })
    }

    const fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    const fn format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    fn resize(&mut self, ctx: &VulkanHostContext, width: u32, height: u32) {
        let clamped_w = width.max(1);
        let clamped_h = height.max(1);
        if self.config.width == clamped_w && self.config.height == clamped_h {
            return;
        }
        self.config.width = clamped_w;
        self.config.height = clamped_h;
        if let Some(ref surface) = self.surface {
            surface.configure(ctx.device(), &self.config);
        }
    }

    fn reconfigure_with_size(&mut self, ctx: &VulkanHostContext, width: u32, height: u32) {
        let clamped_w = width.max(1);
        let clamped_h = height.max(1);
        self.config.width = clamped_w;
        self.config.height = clamped_h;
        if let Some(ref surface) = self.surface {
            let caps = surface.get_capabilities(ctx.adapter());
            if let Ok(updated) = build_nested_surface_config(&caps, clamped_w, clamped_h) {
                self.config = updated;
            }
            surface.configure(ctx.device(), &self.config);
        }
    }

    fn acquire_current_texture(&self) -> wgpu::CurrentSurfaceTexture {
        match &self.surface {
            Some(surface) => surface.get_current_texture(),
            None => wgpu::CurrentSurfaceTexture::Lost,
        }
    }

    fn drop_surface(&mut self) {
        self.surface = None;
    }

    fn recreate(
        &mut self,
        ctx: &VulkanHostContext,
        window: &Arc<Window>,
        width: u32,
        height: u32,
    ) -> Result<(), GpuError> {
        self.surface = None;
        let replacement = Self::new(ctx, window, width, height)?;
        *self = replacement;
        Ok(())
    }
}

/// One-shot `winit` [`ApplicationHandler`] used during startup to create the nested window inside
/// [`ApplicationHandler::resumed`] without deprecated `EventLoop::create_window`.
struct WindowBootstrap {
    attrs: Option<WindowAttributes>,
    window: Option<Result<Arc<Window>, String>>,
}

impl ApplicationHandler for WindowBootstrap {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = self.attrs.take().unwrap_or_default();
        self.window = Some(
            event_loop
                .create_window(attrs)
                .map(Arc::new)
                .map_err(|err| err.to_string()),
        );
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: WinitWindowId,
        _event: WindowEvent,
    ) {
    }
}

/// Per-frame `winit` [`ApplicationHandler`] collecting translated [`NestedEvent`]s via
/// [`EventLoopExtPumpEvents::pump_app_events`].
struct FrameEventCollector<'a> {
    adapter: &'a mut NestedInputAdapter,
    start_time: Instant,
    events: &'a mut Vec<NestedEvent>,
}

impl ApplicationHandler for FrameEventCollector<'_> {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: WinitWindowId,
        event: WindowEvent,
    ) {
        let time_us = u64::try_from(self.start_time.elapsed().as_micros()).unwrap_or(u64::MAX);
        if let Some(mapped) = self.adapter.translate_window_event(&event, time_us) {
            self.events.push(mapped);
        }
    }
}

/// Synchronizes [`KylverState`] output geometry and [`NestedInputAdapter`] physical window
/// dimensions against `window.inner_size()`, returning clamped `(width, height)` suitable for
/// `wgpu::Surface` configuration or recreation.
fn sync_nested_window_dimensions(
    window: &Window,
    state: &mut KylverState,
    input_adapter: &mut NestedInputAdapter,
) -> (u32, u32) {
    let phys = window.inner_size();
    let width = phys.width.max(1);
    let height = phys.height.max(1);
    input_adapter.set_window_size(width, height);
    let current_phys = state
        .primary_output()
        .map(|out| (out.info.width, out.info.height));
    if current_phys != Some((width, height)) {
        let phys_size = Size::new(
            i32::try_from(width).unwrap_or(i32::MAX),
            i32::try_from(height).unwrap_or(i32::MAX),
        );
        state.resize_output(phys_size);
    }
    (width, height)
}

/// Recovers the nested Stage B GPU stack after `GPU_LOST`: drops the old `wgpu::Surface`, resets
/// `StageBSceneHost` + `MemfdPanelHost`, recreates and reconfigures `wgpu::Surface`, re-syncs
/// Vulkan `zwp_linux_dmabuf_v1` / `linux-drm-syncobj-v1`, flushes deferred shell `frame_done`s,
/// and broadcasts `gpu_reset` to `kylver-shell`.
fn recover_nested_gpu(
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
    scene: &mut StageBSceneHost,
    surface_host: &mut NestedSurfaceHost,
    input_adapter: &mut NestedInputAdapter,
    window: &Arc<Window>,
    recovery: &mut SurfaceRecoveryState,
) -> anyhow::Result<()> {
    warn!("initiating Stage B nested GPU_LOST recovery");
    // Drop the old surface first so its swapchain releases cleanly before `VkDevice` teardown.
    surface_host.drop_surface();

    scene
        .reset_for_gpu_lost(panel_host)
        .context("failed to reset StageBSceneHost and VulkanHostContext after GPU_LOST")?;

    let (width, height) = sync_nested_window_dimensions(window, state, input_adapter);
    surface_host
        .recreate(panel_host.context(), window, width, height)
        .context("failed to recreate nested wgpu::Surface after GPU_LOST")?;

    let dmabuf_advertised = sync_vulkan_protocols(state, panel_host.context());
    state.shell.flush_frame_dones();
    state.shell.send_gpu_reset();
    state.rune_surfaces.flush_frame_dones();
    state.rune_surfaces.send_gpu_reset();
    recovery.record_gpu_reset();

    info!(
        adapter = %panel_host.context().capabilities().adapter_name,
        surface_format = ?surface_host.format(),
        dmabuf_advertised,
        resets = recovery.gpu_reset_count(),
        "completed Stage B nested GPU_LOST recovery"
    );
    Ok(())
}

/// Runs the nested `winit` + `wgpu::Surface` Stage B development compositor on the current thread.
///
/// # Errors
/// Returns an error if the `winit` event loop/window, [`VulkanHostContext`], `wgpu::Surface`,
/// [`StageBSceneHost`], Wayland display/socket, or `GPU_LOST` recovery fails.
pub fn run(config: CompositorConfig) -> anyhow::Result<()> {
    let signal_watcher =
        ShutdownSignalWatcher::new().context("failed to register POSIX shutdown signal watcher")?;

    let mut display: Display<KylverState> = crate::backend::create_wayland_display()?;
    let display_handle = display.handle();

    let (listener, socket_name, _) =
        crate::backend::headless::bind_socket(config.socket_name.as_deref())?;

    let window_attrs = WindowAttributes::default()
        .with_title(format!("kylver (nested dev — {socket_name})"))
        .with_inner_size(LogicalSize::new(
            f64::from(config.initial_size.width.max(320)),
            f64::from(config.initial_size.height.max(240)),
        ));

    // Declaration order controls drop order on exit:
    // `surface_host` -> `scene` -> `panel_host` -> `window` -> `event_loop`.
    let mut event_loop = EventLoop::new()
        .map_err(|err| anyhow::anyhow!("failed to create nested winit event loop: {err}"))?;
    event_loop.set_control_flow(ControlFlow::Poll);

    let mut bootstrap = WindowBootstrap {
        attrs: Some(window_attrs),
        window: None,
    };
    let init_status = event_loop.pump_app_events(Some(Duration::ZERO), &mut bootstrap);
    if matches!(init_status, PumpStatus::Exit(_)) {
        anyhow::bail!("winit event loop exited before creating nested window");
    }
    let window = bootstrap
        .window
        .ok_or_else(|| anyhow::anyhow!("winit event loop did not resume to create nested window"))?
        .map_err(|err| anyhow::anyhow!("failed to create nested winit window: {err}"))?;

    let is_x11 = window
        .window_handle()
        .map(|handle| {
            matches!(
                handle.as_raw(),
                RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_)
            )
        })
        .unwrap_or(false);

    let initial_phys = window.inner_size();
    let initial_w = initial_phys.width.max(1);
    let initial_h = initial_phys.height.max(1);
    let initial_scale_120 = scale_factor_to_scale_120(window.scale_factor());
    let initial_size = Size::new(
        i32::try_from(initial_w).unwrap_or(i32::MAX),
        i32::try_from(initial_h).unwrap_or(i32::MAX),
    );

    let vulkan_ctx = VulkanHostContext::new()
        .context("failed to initialize Stage B VulkanHostContext for nested backend")?;
    let mut panel_host = MemfdPanelHost::new_internal_texture(vulkan_ctx);
    let mut scene = StageBSceneHost::new(panel_host.context())
        .context("failed to initialize StageBSceneHost for nested backend")?;
    let mut surface_host =
        NestedSurfaceHost::new(panel_host.context(), &window, initial_w, initial_h)
            .context("failed to create and configure nested wgpu::Surface")?;

    let theme_store = match config.user_theme_path.clone() {
        Some(path) => kylver_tokens::ThemeStore::load_from_paths(None, Some(path)),
        None => kylver_tokens::ThemeStore::load_default(),
    };
    let mut state = KylverState::new_with_config_paths(
        display_handle,
        socket_name.clone(),
        initial_size,
        true,
        config.layouts_dir.as_deref(),
        config.workflows_dir.as_deref(),
        config.active_layout.as_deref(),
        theme_store,
        config.keybinds_path.clone(),
        config.settings_socket_path.clone(),
    )?;
    let _ = apply_nested_scale_120(&mut state, initial_scale_120);
    let _ = scene.sync_cursor_generation(&state);

    let dmabuf_advertised = sync_vulkan_protocols(&mut state, panel_host.context());

    let control_socket_path =
        resolve_control_socket_path(config.control_socket.as_deref(), &socket_name);
    let mut ipc_server = match IpcServer::bind(control_socket_path) {
        Ok(srv) => Some(srv),
        Err(err) => {
            warn!(error = %err, "failed to bind control IPC socket; continuing without kylverctl IPC");
            None
        }
    };

    let mut xwayland = match XWaylandHost::start(&mut state) {
        Ok(xw) => Some(xw),
        Err(err) => {
            warn!(error = %err, "XWayland disabled; continuing with native Wayland only");
            None
        }
    };

    let mut security_contexts = SecurityContextHost::new()
        .context("failed to initialize security-context listener host")?;

    let mut dbus_bridge = DbusBridge::try_start(&state);

    let external_trust = (config.shell_ownership == ShellOwnershipMode::ExternalSystemd)
        .then(|| ExternalShellTrustConfig::for_current_user(config.shell_binary.as_deref()));

    let session_env = build_session_env(
        &socket_name,
        ipc_server.as_ref().map(IpcServer::socket_path),
        config.enable_keyring,
    );
    let session_env_pairs = session_env.as_pairs();
    let session_env_sync = SessionEnvSync::new();
    let session_env_published = if !state.headless_mode {
        let report = session_env_sync.publish_startup(&session_env);
        debug!(
            systemd_updated = report.systemd_updated,
            dbus_updated = report.dbus_updated,
            "published compositor startup session environment"
        );
        report.systemd_updated
    } else {
        false
    };

    let mut shell_supervisor =
        ShellSupervisor::with_defaults(config.shell_ownership, config.shell_binary.clone());
    let mut locker_supervisor = LockerSupervisor::with_defaults(config.shell_binary.clone());
    let mut logind = LogindBridge::try_start(LogindConfig::load_default(), None);
    state.sync_shell_supervisor_telemetry(
        shell_supervisor.mode(),
        shell_supervisor.status(),
        shell_supervisor.restart_count(),
    );

    if let Some(path) = config.ready_file.as_deref()
        && let Err(err) = write_ready_file(path, &socket_name)
    {
        if let Some(ref mut xw) = xwayland {
            xw.shutdown(&mut state);
        }
        drop(ipc_server.take());
        drop(listener);
        if session_env_published {
            let _ = session_env_sync.unset_session_env();
        }
        drop(signal_watcher);
        return Err(err);
    }

    let sd_notify = SdNotifyGuard::notify_ready(&format!(
        "kylver nested compositor listening on {socket_name}"
    ));

    shell_supervisor.start_initial(
        &display.handle(),
        &socket_name,
        &session_env_pairs,
        Instant::now(),
    );
    state.sync_shell_supervisor_telemetry(
        shell_supervisor.mode(),
        shell_supervisor.status(),
        shell_supervisor.restart_count(),
    );

    let caps = panel_host.context().capabilities();
    info!(
        wayland_display = %socket_name,
        control_socket = ?ipc_server.as_ref().map(IpcServer::socket_path),
        shell_ownership = shell_supervisor.mode().as_str(),
        adapter = %caps.adapter_name,
        software_vulkan = caps.is_software_rasterizer,
        surface_format = ?surface_host.format(),
        width = initial_size.width,
        height = initial_size.height,
        dmabuf_advertised,
        active_layout = %state.layout_registry.active_id(),
        luau_layout_loaded = state.layout_registry.is_plugin_loaded(),
        workflows = ?state.workflow_registry.loaded_ids(),
        "kylver Stage B nested dev compositor started (Mod+Return: terminal, Mod+W: close, Mod+Arrows/Mod+Shift+HJKL: resize, Mod+LeftDrag: move/swap, Mod+RightDrag: resize, Mod+F: float, Mod+Tab: focus, Mod+Shift+E: quit)"
    );
    spawn_initial_command(&config.spawn_command, &session_env);

    if config.enable_autostart && !state.headless_mode {
        let systemd_autostart_active = session_env_sync.is_systemd_autostart_active();
        let report =
            AutostartRunner::launch_if_not_systemd_managed(&session_env, systemd_autostart_active);
        debug!(
            skipped_systemd = report.skipped_systemd,
            launched = report.launched_immediate.len(),
            delayed = report.scheduled_delayed.len(),
            failed = report.failed.len(),
            "completed XDG autostart evaluation"
        );
    }

    let mut clients = Vec::new();
    let mut input_adapter = NestedInputAdapter::new(initial_w, initial_h, is_x11);
    let mut ssd_buttons = SsdButtonTracker::new();
    let mut pending_events = Vec::with_capacity(32);
    let mut surface_recovery = SurfaceRecoveryState::new();
    let mut dpms = DpmsController::new();
    if let Some(primary) = state.primary_output() {
        dpms.register_output(&primary.info.name, OutputPowerState::On);
    }
    let mut last_core_dpms_on = state.core.is_dpms_on();
    let mut locked_frame_submitted = false;
    let mut needs_redraw = true;
    let mut dpms_black_presented = false;
    let mut dpms_force_black_repaint = false;
    let mut last_inactive_frame_cb = Instant::now();

    if let Some(sig) = signal_watcher.drain_signal() {
        info!(
            signal = %sig,
            "received shutdown signal during startup; stopping nested compositor"
        );
        state.should_quit = true;
    }

    let loop_result: anyhow::Result<()> = (|| {
        while !state.should_quit {
            if let Some(sig) = signal_watcher.drain_signal() {
                info!(
                    signal = %sig,
                    "received shutdown signal; stopping nested compositor"
                );
                state.should_quit = true;
                break;
            }

            let loop_start = Instant::now();

            pending_events.clear();
            let status = {
                let mut collector = FrameEventCollector {
                    adapter: &mut input_adapter,
                    start_time: state.start_time,
                    events: &mut pending_events,
                };
                event_loop.pump_app_events(Some(Duration::ZERO), &mut collector)
            };

            let ssd_policy = scene.ssd_negotiation();
            for event in pending_events.drain(..) {
                let is_expose = matches!(event, NestedEvent::RedrawRequested);
                let outcome = apply_nested_event_with_dpms(
                    event,
                    &mut state,
                    &mut scene.ssd_hover,
                    &mut ssd_buttons,
                    ssd_policy,
                    &mut dpms,
                    Instant::now(),
                );
                if outcome.dpms_woken {
                    last_core_dpms_on = state.core.is_dpms_on();
                }
                if outcome.needs_redraw {
                    needs_redraw = true;
                }
                if let Some((w, h)) = outcome.resized {
                    surface_host.resize(panel_host.context(), w, h);
                    if !state.core.is_dpms_on() {
                        dpms_force_black_repaint = true;
                    }
                } else if outcome.scale_120_changed.is_some() {
                    let (w, h) =
                        sync_nested_window_dimensions(&window, &mut state, &mut input_adapter);
                    surface_host.resize(panel_host.context(), w, h);
                    if !state.core.is_dpms_on() {
                        dpms_force_black_repaint = true;
                    }
                } else if is_expose && !state.core.is_dpms_on() {
                    dpms_force_black_repaint = true;
                }
                if let Some(icon) = outcome.ssd_cursor_icon {
                    window.set_cursor(map_ssd_cursor_icon(icon));
                }
            }

            if matches!(status, PumpStatus::Exit(_)) || state.should_quit {
                break;
            }

            state.poll_plugin_reloads();
            let _ = state.poll_capture_completions();
            while let Some(change) = state.take_pending_output_change() {
                if state
                    .primary_output()
                    .is_some_and(|primary| primary.info.name == change.name)
                {
                    let target_w = change.width.max(1);
                    let target_h = change.height.max(1);
                    if (target_w, target_h) != surface_host.size() {
                        let _ = window.request_inner_size(PhysicalSize::new(target_w, target_h));
                    }
                }
                needs_redraw = true;
            }

            // Accept any pending Wayland client connections.
            while let Some(stream) = listener.accept().context("Wayland socket accept failed")? {
                let client_state = classify_accepted_client(
                    &stream,
                    config.shell_ownership,
                    external_trust.as_ref(),
                );
                match display
                    .handle()
                    .insert_client(stream, Arc::new(client_state))
                {
                    Ok(client) => clients.push(client),
                    Err(err) => warn!(error = %err, "failed to insert Wayland client"),
                }
            }

            security_contexts.poll(&mut state, &display.handle());

            display
                .dispatch_clients(&mut state)
                .context("Wayland client dispatch failed")?;

            security_contexts.poll(&mut state, &display.handle());

            if let Some(ref mut xw) = xwayland {
                xw.dispatch(&mut state);
            }
            let _ = state.poll_clipboard_persistence();

            // Reclaim GPU textures immediately for destroyed client `wl_buffer` objects.
            let evicted = state.take_evicted_client_buffers();
            scene.evict_client_buffers(&evicted);

            if let Some(ref mut srv) = ipc_server
                && srv.poll(&mut state)
            {
                needs_redraw = true;
            }

            if poll_shell_supervisor(
                &mut shell_supervisor,
                &display.handle(),
                &mut state,
                &socket_name,
                &session_env_pairs,
                true,
            ) {
                needs_redraw = true;
            }

            if dbus_bridge.poll(&mut state) {
                needs_redraw = true;
            }

            let poll_now = Instant::now();
            if state.poll_session_lock() {
                needs_redraw = true;
            }
            state.poll_idle_notifications(poll_now);
            if state.poll_key_repeat(poll_now) {
                needs_redraw = true;
            }
            if !state.is_session_lock_secure() {
                locked_frame_submitted = false;
            }
            if logind
                .poll(&mut state, locked_frame_submitted, poll_now)
                .handled_any
            {
                needs_redraw = true;
            }
            if !matches!(
                locker_supervisor.poll(&mut state, &socket_name, &session_env_pairs, poll_now),
                LockerPollOutcome::Unchanged
            ) {
                needs_redraw = true;
            }

            if state.tick_stash_suspend(Instant::now()) {
                needs_redraw = true;
            }
            if state.tick_night_light() {
                needs_redraw = true;
            }
            if !state
                .gamma_control
                .take_night_light_resume_needed()
                .is_empty()
            {
                needs_redraw = true;
            }

            if scene.sync_cursor_generation(&state) {
                window.set_cursor(map_ssd_cursor_icon(scene.ssd_hover.cursor_icon()));
                needs_redraw = true;
            }

            if state.take_needs_redraw() {
                needs_redraw = true;
            }

            if let Some((powered, _target_output)) = state.take_pending_dpms_apply() {
                last_core_dpms_on = state.core.is_dpms_on();
                let mode = if powered { DpmsMode::On } else { DpmsMode::Off };
                let _ = dpms.apply_mode(mode, Instant::now());
                if powered {
                    dpms.clear_wake_key_swallow();
                }
            }
            let dpms_on = state.core.is_dpms_on();
            if dpms_on != last_core_dpms_on {
                last_core_dpms_on = dpms_on;
                let mode = if dpms_on { DpmsMode::On } else { DpmsMode::Off };
                let _ = dpms.apply_mode(mode, Instant::now());
                if dpms_on {
                    dpms.clear_wake_key_swallow();
                }
            }
            if dpms_on && dpms_black_presented {
                dpms_black_presented = false;
                dpms_force_black_repaint = false;
                if let Some(primary_id) = state.primary_output().map(|out| out.id) {
                    let _ = state.set_output_powered_for_lock(primary_id, true);
                }
                needs_redraw = true;
            }

            let dpms_action =
                plan_nested_dpms_render(dpms_on, dpms_black_presented, dpms_force_black_repaint);

            let (should_render, render_dpms_black_only) = match dpms_action {
                NestedDpmsRenderAction::RenderScene => {
                    let animating = state.tick_animations();
                    if state.take_needs_redraw() {
                        needs_redraw = true;
                    }
                    let deco_updated = scene.sync_window_decorations(
                        panel_host.context(),
                        panel_host.context_generation(),
                        &mut state,
                    );
                    let wallpaper_updated = scene.sync_wallpaper(&state);

                    let dirty = needs_redraw
                        || animating
                        || state.night_light.is_toggle_ramping()
                        || deco_updated
                        || wallpaper_updated
                        || state.shell.has_pending_commits()
                        || state.shell.any_wants_next_frame()
                        || state.rune_surfaces.has_pending_commits()
                        || state.rune_surfaces.any_wants_next_frame()
                        || scene.has_active_crossfades()
                        || state.session_lock.has_pending_locked_outputs();
                    (dirty, false)
                }
                NestedDpmsRenderAction::RenderBlackClear => (true, true),
                NestedDpmsRenderAction::PauseRedraw => (false, false),
            };

            let mut trigger_gpu_lost = panel_host.gpu_lost();
            let mut ran_captures = false;
            let mut sent_visible_frame_callbacks = false;

            if !trigger_gpu_lost && should_render {
                let acquired = match surface_host.acquire_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(frame) => {
                        surface_recovery.record_acquire_ok();
                        Some((frame, false))
                    }
                    wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                        let _ = surface_recovery.record_acquire_issue(
                            SurfaceAcquireIssue::Suboptimal,
                            panel_host.gpu_lost(),
                        );
                        Some((frame, true))
                    }
                    other => {
                        let issue = match other {
                            wgpu::CurrentSurfaceTexture::Outdated => SurfaceAcquireIssue::Outdated,
                            wgpu::CurrentSurfaceTexture::Lost => SurfaceAcquireIssue::Lost,
                            wgpu::CurrentSurfaceTexture::Timeout => SurfaceAcquireIssue::Timeout,
                            wgpu::CurrentSurfaceTexture::Occluded => SurfaceAcquireIssue::Occluded,
                            wgpu::CurrentSurfaceTexture::Validation => {
                                SurfaceAcquireIssue::Validation
                            }
                            wgpu::CurrentSurfaceTexture::Success(_)
                            | wgpu::CurrentSurfaceTexture::Suboptimal(_) => unreachable!(),
                        };
                        match surface_recovery.record_acquire_issue(issue, panel_host.gpu_lost()) {
                            SurfaceAcquireAction::Reconfigure => {
                                debug!(?issue, "nested wgpu::Surface outdated; reconfiguring");
                                let (w, h) = sync_nested_window_dimensions(
                                    &window,
                                    &mut state,
                                    &mut input_adapter,
                                );
                                surface_host.reconfigure_with_size(panel_host.context(), w, h);
                                surface_recovery.record_reconfigured();
                                needs_redraw = true;
                            }
                            SurfaceAcquireAction::RecreateSurface => {
                                warn!(?issue, "nested wgpu::Surface lost; recreating surface");
                                let (w, h) = sync_nested_window_dimensions(
                                    &window,
                                    &mut state,
                                    &mut input_adapter,
                                );
                                if let Err(err) =
                                    surface_host.recreate(panel_host.context(), &window, w, h)
                                {
                                    warn!(
                                        error = %err,
                                        "recreating nested wgpu::Surface failed; escalating to GPU_LOST recovery"
                                    );
                                    trigger_gpu_lost = true;
                                } else {
                                    surface_recovery.record_surface_recreated();
                                    needs_redraw = true;
                                }
                            }
                            SurfaceAcquireAction::SkipFrame => {
                                debug!(?issue, "nested wgpu::Surface skipped frame");
                                needs_redraw = true;
                            }
                            SurfaceAcquireAction::TriggerGpuLost => {
                                warn!(
                                    ?issue,
                                    "nested wgpu::Surface failure; triggering GPU_LOST recovery"
                                );
                                trigger_gpu_lost = true;
                            }
                        }
                        None
                    }
                };

                if let Some((frame, suboptimal)) = acquired {
                    let frame_view = frame
                        .texture
                        .create_view(&wgpu::TextureViewDescriptor::default());

                    if render_dpms_black_only {
                        let mut encoder = panel_host.context().device().create_command_encoder(
                            &wgpu::CommandEncoderDescriptor {
                                label: Some("kylver-nested-dpms-black-clear"),
                            },
                        );
                        {
                            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                                label: Some("kylver-nested-dpms-black-pass"),
                                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                                    view: &frame_view,
                                    depth_slice: None,
                                    resolve_target: None,
                                    ops: wgpu::Operations {
                                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                                        store: wgpu::StoreOp::Store,
                                    },
                                })],
                                depth_stencil_attachment: None,
                                timestamp_writes: None,
                                occlusion_query_set: None,
                                multiview_mask: None,
                            });
                        }
                        panel_host
                            .context()
                            .queue()
                            .submit(std::iter::once(encoder.finish()));
                        drop(frame_view);

                        if panel_host.gpu_lost() {
                            drop(frame);
                            trigger_gpu_lost = true;
                        } else {
                            window.pre_present_notify();
                            panel_host.context().queue().present(frame);
                            dpms_black_presented = true;
                            dpms_force_black_repaint = false;
                            needs_redraw = false;
                            if let Some(primary_id) = state.primary_output().map(|out| out.id) {
                                let _ = state.set_output_powered_for_lock(primary_id, false);
                            }
                            state.ack_headless_shell_frames();
                            state.shell.flush_frame_dones();
                            state.rune_surfaces.flush_frame_dones();
                            if suboptimal {
                                let (w, h) = sync_nested_window_dimensions(
                                    &window,
                                    &mut state,
                                    &mut input_adapter,
                                );
                                surface_host.reconfigure_with_size(panel_host.context(), w, h);
                                surface_recovery.record_reconfigured();
                                dpms_force_black_repaint = true;
                            }
                        }
                    } else {
                        let rendered_locked_frame = state.core.is_locked();
                        let target_spec =
                            build_nested_output_render_spec(&state, surface_host.size());
                        let presentation_feedbacks =
                            PendingPresentationFeedbacks::collect_visible(&state, false, false);
                        let render_res = scene.render_output_frame_into_view(
                            &mut state,
                            &mut panel_host,
                            &frame_view,
                            Some(&frame.texture),
                            surface_host.format(),
                            target_spec,
                            StageBRenderOptions {
                                include_cursor: false,
                                exclude_capture_ui: false,
                                only_window: None,
                                target_source_key: None,
                            },
                        );
                        drop(frame_view);

                        match render_res {
                            Ok(_report) => {
                                // Reuse the rendered swapchain texture directly when `COPY_SRC` is
                                // supported (before `present()` consumes `frame`).
                                state.process_wgpu_captures(
                                    &mut scene,
                                    &mut panel_host,
                                    Some((
                                        &frame.texture,
                                        surface_host.format(),
                                        surface_host.size(),
                                    )),
                                    false,
                                );
                                ran_captures = true;

                                if panel_host.gpu_lost() {
                                    drop(frame);
                                    drop(presentation_feedbacks);
                                    trigger_gpu_lost = true;
                                } else {
                                    window.pre_present_notify();
                                    panel_host.context().queue().present(frame);
                                    let present_time =
                                        current_clock_duration(state.presentation_clock_id());
                                    let refresh_mhz =
                                        u32::try_from(state.last_output_refresh_mhz.max(1_000))
                                            .unwrap_or(60_000);
                                    let refresh = compute_presentation_refresh(
                                        mode_frame_interval(refresh_mhz),
                                        false,
                                    );
                                    let mut confirmed_session_lock = false;
                                    if let Some(primary) = state.primary_output() {
                                        let output_id = primary.id;
                                        let wl_output = primary.wl_output.clone();
                                        presentation_feedbacks.deliver_with_flags(
                                            &wl_output,
                                            present_time,
                                            refresh,
                                            0,
                                            wp_presentation_feedback::Kind::empty(),
                                        );
                                        state.record_output_vblank(output_id, present_time, 0);
                                        if rendered_locked_frame {
                                            confirmed_session_lock =
                                                state.mark_output_locked_frame_presented(output_id);
                                        }
                                    } else {
                                        let _ = presentation_feedbacks.discard();
                                    }
                                    panel_host.advance_frame();
                                    let _ = panel_host.reclaim_idle_renderers(120);
                                    state.record_presented_frame();
                                    locked_frame_submitted = state.is_session_lock_secure();
                                    if locked_frame_submitted
                                        && matches!(
                                            logind.sleep_state(),
                                            SleepInhibitState::WaitingForLock { .. }
                                        )
                                    {
                                        let _ = logind.poll(&mut state, true, Instant::now());
                                    }
                                    state.send_visible_frame_callbacks();
                                    sent_visible_frame_callbacks = true;
                                    state.shell.flush_frame_dones();
                                    state.rune_surfaces.flush_frame_dones();
                                    if suboptimal {
                                        let (w, h) = sync_nested_window_dimensions(
                                            &window,
                                            &mut state,
                                            &mut input_adapter,
                                        );
                                        surface_host.reconfigure_with_size(
                                            panel_host.context(),
                                            w,
                                            h,
                                        );
                                        surface_recovery.record_reconfigured();
                                        needs_redraw = true;
                                    } else {
                                        needs_redraw = confirmed_session_lock;
                                    }
                                }
                            }
                            Err(GpuError::DeviceLost) => {
                                drop(frame);
                                warn!("Stage B nested render returned GpuError::DeviceLost");
                                trigger_gpu_lost = true;
                            }
                            Err(err) => {
                                drop(frame);
                                warn!(error = %err, "Stage B nested frame render failed");
                                if panel_host.gpu_lost() {
                                    trigger_gpu_lost = true;
                                }
                            }
                        }
                    }
                }
            } else {
                if !dpms_on {
                    state.ack_headless_shell_frames();
                    if dpms_black_presented && state.is_session_lock_secure() {
                        locked_frame_submitted = true;
                    }
                }
                state.shell.flush_frame_dones();
                state.rune_surfaces.flush_frame_dones();
            }

            if trigger_gpu_lost || panel_host.gpu_lost() {
                recover_nested_gpu(
                    &mut state,
                    &mut panel_host,
                    &mut scene,
                    &mut surface_host,
                    &mut input_adapter,
                    &window,
                    &mut surface_recovery,
                )?;
                needs_redraw = true;
            } else if !ran_captures {
                state.process_wgpu_captures(&mut scene, &mut panel_host, None, false);
                if panel_host.gpu_lost() {
                    recover_nested_gpu(
                        &mut state,
                        &mut panel_host,
                        &mut scene,
                        &mut surface_host,
                        &mut input_adapter,
                        &window,
                        &mut surface_recovery,
                    )?;
                    needs_redraw = true;
                }
            }

            // Deliver frame callbacks to visible and actively captured off-workspace windows even
            // when the active workspace is idle (so toplevel screencasts on inactive workspaces
            // continue at full nested cadence), while throttling uncaptured inactive-workspace
            // windows to `INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL`.
            if dpms_on {
                if !sent_visible_frame_callbacks && state.has_visible_pending_frame_callbacks() {
                    state.send_visible_frame_callbacks();
                }
                if state.has_inactive_pending_frame_callbacks()
                    && last_inactive_frame_cb.elapsed()
                        >= INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL
                {
                    state.send_inactive_frame_callbacks();
                    last_inactive_frame_cb = Instant::now();
                }
            }

            // Unconditionally flush any deferred shell and Rune surface `frame_done` acknowledgements
            // (including from offscreen capture passes, skipped frames, or `GPU_LOST` recovery) before
            // flushing the Wayland socket so out-of-process clients never stall.
            state.shell.flush_frame_dones();
            state.rune_surfaces.flush_frame_dones();

            state
                .flush_display_clients(&mut display)
                .context("Wayland client flush failed")?;

            let now = Instant::now();
            let base_interval = if ipc_server.as_ref().is_some_and(IpcServer::has_active_io) {
                Duration::from_millis(4)
            } else {
                NESTED_FRAME_INTERVAL
            };
            let target_interval = compute_nested_wait_interval(
                base_interval,
                &[
                    state.capture.next_recording_wait(),
                    shell_supervisor.next_wakeup(now),
                    xwayland.as_ref().and_then(|xw| xw.next_wakeup(now)),
                    state.night_light.next_wakeup(now),
                    state.next_idle_deadline(now),
                    state.next_stash_freeze_deadline(now),
                    state.next_key_repeat_deadline(now),
                    logind.next_deadline(now),
                    locker_supervisor.next_deadline(now),
                ],
            );
            if let Some(wake_at) = now.checked_add(target_interval) {
                event_loop.set_control_flow(ControlFlow::WaitUntil(wake_at));
            }
            if let Some(remaining) = target_interval.checked_sub(loop_start.elapsed()) {
                std::thread::sleep(remaining);
            }
        }
        Ok(())
    })();

    // Deterministic teardown sequence:
    // 1. Stop XWayland first (suppresses automatic restarts during shutdown).
    if let Some(ref mut xw) = xwayland {
        xw.shutdown(&mut state);
    }
    // 2. Gracefully stop any compositor-owned kylver-shell and built-in locker child processes.
    locker_supervisor.shutdown(Duration::from_secs(2));
    shell_supervisor.shutdown(Duration::from_secs(2));
    // 3. (DRM-only CTM and explicit-sync release cleanup is N/A in nested backend.)
    // 4. Drop control IPC server (flushes pending responses & removes socket) and Wayland listener.
    drop(ipc_server.take());
    drop(listener);
    // 5. Unset exported systemd user session environment keys if published on startup.
    if session_env_published {
        let _ = session_env_sync.unset_session_env();
    }
    // 6. Emit STOPPING=1 via SdNotifyGuard drop.
    drop(sd_notify);
    drop(signal_watcher);

    info!(wayland_display = %socket_name, "kylver Stage B nested dev compositor exited");
    loop_result
}

/// Computes the earliest wakeup interval for the nested event loop across the base frame pace
/// and all optional subsystem deadlines (capture, shell supervisor, XWayland, Night Light,
/// `ext-idle-notify-v1`, `logind`, and locker backoff).
#[must_use]
fn compute_nested_wait_interval(base: Duration, deadlines: &[Option<Duration>]) -> Duration {
    let mut interval = base;
    for wait in deadlines.iter().flatten() {
        interval = interval.min(*wait);
    }
    interval
}

#[cfg(test)]
mod tests {
    use kylver_core::{Action, Rect, Size, WindowId};
    use kylver_ssd::{SsdHitZone, SsdMetrics, SsdWindowState, compute_titlebar_layout};
    use smithay::{
        backend::input::{Axis, AxisSource, ButtonState, KeyState, KeyboardKeyEvent},
        reexports::wayland_server::Display,
    };
    use winit::{
        dpi::PhysicalPosition,
        event::{ElementState, MouseButton, MouseScrollDelta},
        keyboard::{KeyCode, NativeKeyCode, PhysicalKey},
    };

    use crate::state::ClientState;

    use super::*;

    fn make_caps(
        formats: Vec<wgpu::TextureFormat>,
        present_modes: Vec<wgpu::PresentMode>,
        alpha_modes: Vec<wgpu::CompositeAlphaMode>,
        usages: wgpu::TextureUsages,
    ) -> wgpu::SurfaceCapabilities {
        wgpu::SurfaceCapabilities {
            formats,
            format_capabilities: Vec::new(),
            present_modes,
            alpha_modes,
            usages,
        }
    }

    fn create_test_state(output_size: Size) -> (Display<KylverState>, KylverState) {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-nested-unit-test".to_owned(),
            output_size,
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.monitor_store = crate::monitors::MonitorConfigStore::in_memory();
        state.night_light = crate::night_light::NightLightManager::in_memory();
        (display, state)
    }

    fn add_floating_window(state: &mut KylverState, rect: Rect) -> WindowId {
        let id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id });
        state.dispatch(Action::SetFloatingRect { id, rect });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
        id
    }

    #[test]
    fn build_nested_surface_config_prefers_bgra_then_rgba_and_fifo() {
        let caps = make_caps(
            vec![
                wgpu::TextureFormat::Rgba8UnormSrgb,
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::TextureFormat::Bgra8Unorm,
            ],
            vec![wgpu::PresentMode::Mailbox, wgpu::PresentMode::Fifo],
            vec![
                wgpu::CompositeAlphaMode::PreMultiplied,
                wgpu::CompositeAlphaMode::Opaque,
            ],
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );

        let cfg = build_nested_surface_config(&caps, 1920, 1080).expect("valid surface config");
        assert_eq!(cfg.format, wgpu::TextureFormat::Bgra8Unorm);
        assert_eq!(cfg.present_mode, wgpu::PresentMode::Fifo);
        assert_eq!(cfg.alpha_mode, wgpu::CompositeAlphaMode::Opaque);
        assert_eq!(cfg.width, 1920);
        assert_eq!(cfg.height, 1080);
        assert!(cfg.usage.contains(wgpu::TextureUsages::RENDER_ATTACHMENT));
        assert!(cfg.usage.contains(wgpu::TextureUsages::COPY_SRC));

        // Falls back to Rgba8Unorm, Mailbox, Auto, and omits COPY_SRC when unsupported.
        let rgba_caps = make_caps(
            vec![
                wgpu::TextureFormat::Bgra8UnormSrgb,
                wgpu::TextureFormat::Rgba8Unorm,
            ],
            vec![wgpu::PresentMode::Immediate, wgpu::PresentMode::Mailbox],
            vec![
                wgpu::CompositeAlphaMode::PostMultiplied,
                wgpu::CompositeAlphaMode::Auto,
            ],
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let rgba_cfg =
            build_nested_surface_config(&rgba_caps, 1280, 720).expect("rgba fallback config");
        assert_eq!(rgba_cfg.format, wgpu::TextureFormat::Rgba8Unorm);
        assert_eq!(rgba_cfg.present_mode, wgpu::PresentMode::Mailbox);
        assert_eq!(rgba_cfg.alpha_mode, wgpu::CompositeAlphaMode::Auto);
        assert_eq!(rgba_cfg.usage, wgpu::TextureUsages::RENDER_ATTACHMENT);

        // Falls back to the first advertised format if neither linear 8-bit format is listed.
        let srgb_only = make_caps(
            vec![wgpu::TextureFormat::Bgra8UnormSrgb],
            vec![wgpu::PresentMode::Immediate],
            vec![wgpu::CompositeAlphaMode::Inherit],
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let srgb_cfg =
            build_nested_surface_config(&srgb_only, 800, 600).expect("srgb fallback config");
        assert_eq!(srgb_cfg.format, wgpu::TextureFormat::Bgra8UnormSrgb);
        assert_eq!(srgb_cfg.present_mode, wgpu::PresentMode::Immediate);
        assert_eq!(srgb_cfg.alpha_mode, wgpu::CompositeAlphaMode::Inherit);
    }

    #[test]
    fn build_nested_surface_config_clamps_zero_dimensions_and_rejects_empty_formats() {
        let caps = make_caps(
            vec![wgpu::TextureFormat::Bgra8Unorm],
            vec![wgpu::PresentMode::Fifo],
            vec![wgpu::CompositeAlphaMode::Opaque],
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let clamped = build_nested_surface_config(&caps, 0, 0).expect("clamped config");
        assert_eq!(clamped.width, 1);
        assert_eq!(clamped.height, 1);

        let clamped_w = build_nested_surface_config(&caps, 0, 720).expect("clamped width");
        assert_eq!(clamped_w.width, 1);
        assert_eq!(clamped_w.height, 720);

        let clamped_h = build_nested_surface_config(&caps, 1280, 0).expect("clamped height");
        assert_eq!(clamped_h.width, 1280);
        assert_eq!(clamped_h.height, 1);

        let empty_caps = make_caps(
            Vec::new(),
            vec![wgpu::PresentMode::Fifo],
            vec![wgpu::CompositeAlphaMode::Opaque],
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let err = build_nested_surface_config(&empty_caps, 1280, 720)
            .expect_err("empty formats must return SurfacePresent error");
        assert!(matches!(err, GpuError::SurfacePresent(_)));
    }

    #[test]
    fn keyboard_scancode_and_repeat_translation() {
        let mut adapter = NestedInputAdapter::new(1280, 720, false);

        // Repeat and synthetic events must be ignored.
        assert!(
            adapter
                .translate_keyboard_input(
                    PhysicalKey::Code(KeyCode::Tab),
                    ElementState::Pressed,
                    true,
                    false,
                    1_000,
                )
                .is_none()
        );
        assert!(
            adapter
                .translate_keyboard_input(
                    PhysicalKey::Code(KeyCode::Tab),
                    ElementState::Pressed,
                    false,
                    true,
                    2_000,
                )
                .is_none()
        );
        assert!(
            adapter
                .translate_keyboard_input(
                    PhysicalKey::Unidentified(NativeKeyCode::Unidentified),
                    ElementState::Pressed,
                    false,
                    false,
                    3_000,
                )
                .is_none()
        );
        assert_eq!(adapter.pressed_key_count(), 0);

        // Press Tab (Linux evdev scancode 15 -> XKB keycode 23).
        let press = adapter
            .translate_keyboard_input(
                PhysicalKey::Code(KeyCode::Tab),
                ElementState::Pressed,
                false,
                false,
                4_000,
            )
            .expect("Tab press must translate");
        match press {
            NestedEvent::Input(InputEvent::Keyboard { event }) => {
                assert_eq!(event.scancode(), 15);
                assert_eq!(event.key_code(), Keycode::from(23_u32));
                assert_eq!(event.state(), KeyState::Pressed);
                assert_eq!(event.count(), 1);
                assert_eq!(Event::time(&event), 4_000);
            }
            other => panic!("unexpected event variant: {other:?}"),
        }
        assert_eq!(adapter.pressed_key_count(), 1);

        // Release Tab decrements count back to 0.
        let release = adapter
            .translate_keyboard_input(
                PhysicalKey::Code(KeyCode::Tab),
                ElementState::Released,
                false,
                false,
                5_000,
            )
            .expect("Tab release must translate");
        match release {
            NestedEvent::Input(InputEvent::Keyboard { event }) => {
                assert_eq!(event.state(), KeyState::Released);
                assert_eq!(event.count(), 0);
            }
            other => panic!("unexpected event variant: {other:?}"),
        }
        assert_eq!(adapter.pressed_key_count(), 0);
    }

    #[test]
    fn mouse_button_and_scroll_delta_translation() {
        assert_eq!(map_mouse_button(MouseButton::Left, false), BTN_LEFT);
        assert_eq!(map_mouse_button(MouseButton::Right, false), BTN_RIGHT);
        assert_eq!(map_mouse_button(MouseButton::Middle, false), BTN_MIDDLE);
        assert_eq!(map_mouse_button(MouseButton::Forward, false), BTN_FORWARD);
        assert_eq!(map_mouse_button(MouseButton::Back, false), BTN_BACK);
        assert_eq!(map_mouse_button(MouseButton::Other(0x113), false), 0x113);
        assert_eq!(map_mouse_button(MouseButton::Other(8), true), 0x113);

        let adapter = NestedInputAdapter::new(1280, 720, false);

        // LineDelta -> AxisSource::Wheel with v120 steps and negated sign matching Smithay.
        match adapter.translate_mouse_wheel(MouseScrollDelta::LineDelta(1.5, -2.0), 10_000) {
            NestedEvent::Input(InputEvent::PointerAxis { event }) => {
                assert_eq!(event.source(), AxisSource::Wheel);
                assert_eq!(event.amount(Axis::Horizontal), None);
                assert_eq!(event.amount(Axis::Vertical), None);
                assert_eq!(event.amount_v120(Axis::Horizontal), Some(-180.0));
                assert_eq!(event.amount_v120(Axis::Vertical), Some(240.0));
            }
            other => panic!("unexpected event variant: {other:?}"),
        }

        // PixelDelta -> AxisSource::Continuous with negated pixel amounts and no v120.
        match adapter.translate_mouse_wheel(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(-12.5, 30.0)),
            20_000,
        ) {
            NestedEvent::Input(InputEvent::PointerAxis { event }) => {
                assert_eq!(event.source(), AxisSource::Continuous);
                assert_eq!(event.amount(Axis::Horizontal), Some(12.5));
                assert_eq!(event.amount(Axis::Vertical), Some(-30.0));
                assert_eq!(event.amount_v120(Axis::Horizontal), None);
                assert_eq!(event.amount_v120(Axis::Vertical), None);
            }
            other => panic!("unexpected event variant: {other:?}"),
        }

        // Mouse button event preserves code and state.
        match adapter.translate_mouse_button(MouseButton::Right, ElementState::Pressed, 30_000) {
            NestedEvent::Input(InputEvent::PointerButton { event }) => {
                assert_eq!(event.button_code(), BTN_RIGHT);
                assert_eq!(event.state(), ButtonState::Pressed);
            }
            other => panic!("unexpected event variant: {other:?}"),
        }
    }

    #[test]
    fn nested_events_drive_resize_close_requested_and_mod_tab_in_kylver_state() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let mut hover = SsdHoverState::new();
        let mut ssd_buttons = SsdButtonTracker::new();
        let policy = SsdNegotiationPolicy::default();
        let mut adapter = NestedInputAdapter::new(1280, 720, false);

        // 1. Resize updates KylverState output size and reports new dimensions for wgpu::Surface.
        let resize_ev = adapter.translate_resize(1600, 900);
        let resize_out =
            apply_nested_event(resize_ev, &mut state, &mut hover, &mut ssd_buttons, policy);
        assert_eq!(resize_out.resized, Some((1600, 900)));
        assert!(resize_out.needs_redraw);
        assert_eq!(state.core.output_size(), Size::new(1600, 900));

        // Zero-sized resize clamps cleanly to 1x1 without panicking.
        let zero_out = apply_nested_event(
            adapter.translate_resize(0, 0),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert_eq!(zero_out.resized, Some((1, 1)));
        assert_eq!(state.core.output_size(), Size::new(1, 1));
        let _ = apply_nested_event(
            adapter.translate_resize(1280, 720),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );

        // 2. Mod+Tab cycles focus between two managed windows via NestedInputBackend.
        let w1 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        let w2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w2 });
        let initial_focus = state.core.focused_window().expect("initial focused window");

        let seq = [
            (PhysicalKey::Code(KeyCode::AltLeft), ElementState::Pressed),
            (PhysicalKey::Code(KeyCode::Tab), ElementState::Pressed),
            (PhysicalKey::Code(KeyCode::Tab), ElementState::Released),
            (PhysicalKey::Code(KeyCode::AltLeft), ElementState::Released),
        ];
        for (idx, (key, elem_state)) in seq.into_iter().enumerate() {
            let ev = adapter
                .translate_keyboard_input(key, elem_state, false, false, (idx as u64 + 1) * 10_000)
                .expect("shortcut key must translate");
            let out = apply_nested_event(ev, &mut state, &mut hover, &mut ssd_buttons, policy);
            assert!(out.needs_redraw);
        }
        let next_focus = state.core.focused_window().expect("focused window");
        assert_ne!(
            next_focus, initial_focus,
            "Mod+Tab must cycle focus to the other managed window"
        );

        // 3. CloseRequested sets `state.should_quit = true`.
        assert!(!state.should_quit);
        let _ = apply_nested_event(
            NestedEvent::CloseRequested,
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert!(state.should_quit);
    }

    #[test]
    fn ssd_hover_and_titlebar_drag_routing_respects_mod_drag() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let rect = Rect::new(120.0, 90.0, 480.0, 320.0);
        let win_id = add_floating_window(&mut state, rect);

        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let layout = compute_titlebar_layout(rect.width, SsdWindowState::Focused, &metrics);
        let drag_x = f64::from(rect.x + layout.title_rect.x + 14.0);
        let drag_y = f64::from(rect.y + layout.bar_rect.y + layout.bar_rect.height * 0.5);

        let mut hover = SsdHoverState::new();
        let mut ssd_buttons = SsdButtonTracker::new();
        let policy = SsdNegotiationPolicy::default();
        let adapter = NestedInputAdapter::new(1280, 720, false);

        // Moving pointer over titlebar updates `ssd_hover` and returns Grab cursor icon.
        let move_ev =
            adapter.translate_cursor_moved(PhysicalPosition::new(drag_x, drag_y), 100_000);
        let move_out =
            apply_nested_event(move_ev, &mut state, &mut hover, &mut ssd_buttons, policy);
        assert_eq!(
            hover.hovered(),
            (Some(win_id), Some(SsdHitZone::TitlebarDrag))
        );
        assert_eq!(move_out.ssd_cursor_icon, Some(SsdCursorIcon::Grab));
        assert_eq!(map_ssd_cursor_icon(SsdCursorIcon::Grab), CursorIcon::Grab);

        // Left-clicking the titlebar starts an interactive move grab without requiring Mod.
        let press_ev =
            adapter.translate_mouse_button(MouseButton::Left, ElementState::Pressed, 110_000);
        let press_out =
            apply_nested_event(press_ev, &mut state, &mut hover, &mut ssd_buttons, policy);
        assert!(press_out.ssd_consumed);
        assert!(
            state.core.active_grab().is_some(),
            "titlebar left click must start an interactive move grab"
        );
        assert_eq!(hover.hovered(), (None, None));

        // Releasing left mouse button consumes the matching SSD release, ends the grab, and
        // refreshes SSD hover/cursor back to Grab.
        let release_ev =
            adapter.translate_mouse_button(MouseButton::Left, ElementState::Released, 120_000);
        let release_out =
            apply_nested_event(release_ev, &mut state, &mut hover, &mut ssd_buttons, policy);
        assert!(release_out.ssd_consumed);
        assert!(ssd_buttons.is_empty());
        assert!(state.core.active_grab().is_none());
        assert_eq!(
            hover.hovered(),
            (Some(win_id), Some(SsdHitZone::TitlebarDrag))
        );
        assert_eq!(release_out.ssd_cursor_icon, Some(SsdCursorIcon::Grab));

        // Holding Mod (`Alt`) while left-clicking the SSD float button must bypass SSD action
        // routing so `Mod+LeftDrag` starts a window move grab instead of toggling floating state.
        let float_btn = layout.float_button.expect("float button must fit");
        let float_x = f64::from(rect.x + float_btn.x + float_btn.width * 0.5);
        let float_y = f64::from(rect.y + float_btn.y + float_btn.height * 0.5);
        let _ = apply_nested_event(
            adapter.translate_cursor_moved(PhysicalPosition::new(float_x, float_y), 130_000),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert_eq!(
            hover.hovered(),
            (Some(win_id), Some(SsdHitZone::ButtonFloat))
        );
        state.modifiers.alt = true;
        let mod_press = apply_nested_event(
            adapter.translate_mouse_button(MouseButton::Left, ElementState::Pressed, 140_000),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert!(!mod_press.ssd_consumed);
        assert!(
            state.core.active_grab().is_some(),
            "Mod+LeftClick over an SSD button must start a compositor move grab"
        );
        assert!(
            state.core.window(win_id).expect("window").floating,
            "Mod+LeftClick over float button must not toggle floating state via SSD"
        );
        let mod_release = apply_nested_event(
            adapter.translate_mouse_button(MouseButton::Left, ElementState::Released, 150_000),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert!(!mod_release.ssd_consumed);
        state.modifiers.alt = false;
        assert!(state.core.active_grab().is_none());

        // Holding Mod while right-clicking the titlebar must still bypass SSD so `Mod+RightDrag`
        // starts a compositor resize grab.
        state.modifiers.alt = true;
        let _ = apply_nested_event(
            adapter.translate_cursor_moved(PhysicalPosition::new(drag_x, drag_y), 160_000),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        let mod_right_press = apply_nested_event(
            adapter.translate_mouse_button(MouseButton::Right, ElementState::Pressed, 170_000),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert!(!mod_right_press.ssd_consumed);
        assert!(
            state.core.active_grab().is_some(),
            "Mod+RightClick over titlebar must start a compositor resize grab"
        );
        let _ = apply_nested_event(
            adapter.translate_mouse_button(MouseButton::Right, ElementState::Released, 180_000),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        state.modifiers.alt = false;
        assert!(state.core.active_grab().is_none());
    }

    #[test]
    fn surface_error_recovery_state_machine_handles_all_variants() {
        let mut recovery = SurfaceRecoveryState::new();

        // Outdated and Suboptimal -> Reconfigure.
        assert_eq!(
            recovery.record_acquire_issue(SurfaceAcquireIssue::Outdated, false),
            SurfaceAcquireAction::Reconfigure
        );
        assert!(recovery.pending_reconfigure());
        recovery.record_reconfigured();
        assert!(!recovery.pending_reconfigure());
        assert_eq!(recovery.reconfigure_count(), 1);

        assert_eq!(
            recovery.record_acquire_issue(SurfaceAcquireIssue::Suboptimal, false),
            SurfaceAcquireAction::Reconfigure
        );
        recovery.record_reconfigured();
        assert_eq!(recovery.reconfigure_count(), 2);

        // Lost while device is healthy -> RecreateSurface.
        assert_eq!(
            recovery.record_acquire_issue(SurfaceAcquireIssue::Lost, false),
            SurfaceAcquireAction::RecreateSurface
        );
        assert!(recovery.pending_surface_recreate());
        recovery.record_surface_recreated();
        assert!(!recovery.pending_surface_recreate());
        assert_eq!(recovery.surface_recreate_count(), 1);

        // Timeout and Occluded -> SkipFrame; resets on acquire ok.
        assert_eq!(
            recovery.record_acquire_issue(SurfaceAcquireIssue::Timeout, false),
            SurfaceAcquireAction::SkipFrame
        );
        assert_eq!(
            recovery.record_acquire_issue(SurfaceAcquireIssue::Occluded, false),
            SurfaceAcquireAction::SkipFrame
        );
        assert_eq!(recovery.consecutive_skips(), 2);
        recovery.record_acquire_ok();
        assert_eq!(recovery.consecutive_skips(), 0);

        // Validation error or any issue when device is lost -> TriggerGpuLost.
        assert_eq!(
            recovery.record_acquire_issue(SurfaceAcquireIssue::Validation, false),
            SurfaceAcquireAction::TriggerGpuLost
        );
        assert!(recovery.pending_gpu_lost());
        recovery.record_gpu_reset();
        assert!(!recovery.pending_gpu_lost());
        assert_eq!(recovery.gpu_reset_count(), 1);

        assert_eq!(
            recovery.record_acquire_issue(SurfaceAcquireIssue::Lost, true),
            SurfaceAcquireAction::TriggerGpuLost
        );
        assert!(recovery.pending_gpu_lost());
        recovery.record_gpu_reset();
        assert_eq!(recovery.gpu_reset_count(), 2);
    }

    #[derive(Default)]
    struct MockShellAndPointerClient {
        compositor: Option<wayland_client::protocol::wl_compositor::WlCompositor>,
        seat: Option<wayland_client::protocol::wl_seat::WlSeat>,
        pointer: Option<wayland_client::protocol::wl_pointer::WlPointer>,
        manager:
            Option<kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1>,
        pointer_buttons: Vec<(u32, u32)>,
    }

    impl wayland_client::Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()>
        for MockShellAndPointerClient
    {
        fn event(
            state: &mut Self,
            registry: &wayland_client::protocol::wl_registry::WlRegistry,
            event: wayland_client::protocol::wl_registry::Event,
            _: &(),
            _: &wayland_client::Connection,
            qh: &wayland_client::QueueHandle<Self>,
        ) {
            use wayland_client::protocol::{
                wl_compositor::WlCompositor, wl_registry, wl_seat::WlSeat,
            };
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor =
                            Some(registry.bind::<WlCompositor, _, _>(name, version.min(6), qh, ()));
                    }
                    "wl_seat" => {
                        state.seat =
                            Some(registry.bind::<WlSeat, _, _>(name, version.min(8), qh, ()));
                    }
                    "kylver_shell_manager_v1" => {
                        use kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1;
                        state.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }

    impl wayland_client::Dispatch<wayland_client::protocol::wl_compositor::WlCompositor, ()>
        for MockShellAndPointerClient
    {
        fn event(
            _: &mut Self,
            _: &wayland_client::protocol::wl_compositor::WlCompositor,
            _: wayland_client::protocol::wl_compositor::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }

    impl wayland_client::Dispatch<wayland_client::protocol::wl_surface::WlSurface, ()>
        for MockShellAndPointerClient
    {
        fn event(
            _: &mut Self,
            _: &wayland_client::protocol::wl_surface::WlSurface,
            _: wayland_client::protocol::wl_surface::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }

    impl wayland_client::Dispatch<wayland_client::protocol::wl_seat::WlSeat, ()>
        for MockShellAndPointerClient
    {
        fn event(
            state: &mut Self,
            seat: &wayland_client::protocol::wl_seat::WlSeat,
            event: wayland_client::protocol::wl_seat::Event,
            _: &(),
            _: &wayland_client::Connection,
            qh: &wayland_client::QueueHandle<Self>,
        ) {
            if let wayland_client::protocol::wl_seat::Event::Capabilities { .. } = event
                && state.pointer.is_none()
            {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }

    impl wayland_client::Dispatch<wayland_client::protocol::wl_pointer::WlPointer, ()>
        for MockShellAndPointerClient
    {
        fn event(
            state: &mut Self,
            _: &wayland_client::protocol::wl_pointer::WlPointer,
            event: wayland_client::protocol::wl_pointer::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
            if let wayland_client::protocol::wl_pointer::Event::Button {
                button,
                state: btn_state,
                ..
            } = event
            {
                state.pointer_buttons.push((button, btn_state.into()));
            }
        }
    }

    impl
        wayland_client::Dispatch<
            kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1,
            (),
        > for MockShellAndPointerClient
    {
        fn event(
            _: &mut Self,
            _: &kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1,
            _: kylver_protocol::wayland::client::kylver_shell_manager_v1::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }

    impl
        wayland_client::Dispatch<
            kylver_protocol::wayland::client::kylver_shell_panel_v1::KylverShellPanelV1,
            (),
        > for MockShellAndPointerClient
    {
        fn event(
            _: &mut Self,
            _: &kylver_protocol::wayland::client::kylver_shell_panel_v1::KylverShellPanelV1,
            _: kylver_protocol::wayland::client::kylver_shell_panel_v1::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }

    fn pump_mock_client(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        conn: &wayland_client::Connection,
        queue: &mut wayland_client::EventQueue<MockShellAndPointerClient>,
        client: &mut MockShellAndPointerClient,
    ) {
        for _ in 0..4 {
            conn.flush().expect("client flush");
            display.dispatch_clients(state).expect("server dispatch");
            display.flush_clients().expect("server flush");
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("client dispatch");
        }
    }

    fn connect_mock_shell_and_pointer(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> (
        wayland_client::Connection,
        wayland_client::EventQueue<MockShellAndPointerClient>,
        MockShellAndPointerClient,
    ) {
        let (server_sock, client_sock) =
            std::os::unix::net::UnixStream::pair().expect("UnixStream::pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell client");

        let conn = wayland_client::Connection::from_socket(client_sock).expect("client conn");
        let mut queue = conn.new_event_queue::<MockShellAndPointerClient>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = MockShellAndPointerClient::default();

        for _ in 0..8 {
            pump_mock_client(display, state, &conn, &mut queue, &mut client);
            if client.compositor.is_some() && client.manager.is_some() && client.pointer.is_some() {
                break;
            }
        }
        assert!(client.compositor.is_some(), "wl_compositor must bind");
        assert!(
            client.manager.is_some(),
            "kylver_shell_manager_v1 must bind"
        );
        assert!(client.pointer.is_some(), "wl_pointer must bind");
        (conn, queue, client)
    }

    #[test]
    fn ssd_non_grabbing_press_release_and_non_left_click_never_leak_to_clients() {
        use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
            PanelLayer as ClientLayer, PanelRole as ClientRole,
        };

        let (mut display, mut state) = create_test_state(Size::new(1280, 720));
        let (conn, mut queue, mut client) =
            connect_mock_shell_and_pointer(&mut display, &mut state);
        let qh = queue.handle();

        // Mount a Background shell panel covering the entire output so the mock Wayland client's
        // `wl_pointer` has live pointer focus beneath the floating windows.
        let bg_surface = client
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&qh, ());
        let bg_panel = client.manager.as_ref().expect("manager").create_panel(
            &bg_surface,
            None,
            ClientRole::Panel,
            ClientLayer::Background,
            "wallpaper".to_owned(),
            &qh,
            (),
        );
        bg_panel.set_geometry(0, 0, 1280, 720);
        bg_panel.set_visible(1);
        pump_mock_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        // Two non-overlapping floating windows: w1 (unfocused) and w2 (focused).
        let rect1 = Rect::new(80.0, 80.0, 420.0, 280.0);
        let w1 = add_floating_window(&mut state, rect1);
        let rect2 = Rect::new(560.0, 80.0, 420.0, 280.0);
        let w2 = add_floating_window(&mut state, rect2);
        assert_eq!(state.core.focused_window(), Some(w2));

        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let layout1 = compute_titlebar_layout(rect1.width, SsdWindowState::Normal, &metrics);
        let layout2 = compute_titlebar_layout(rect2.width, SsdWindowState::Focused, &metrics);

        let mut hover = SsdHoverState::new();
        let mut ssd_buttons = SsdButtonTracker::new();
        let policy = SsdNegotiationPolicy::default();
        let adapter = NestedInputAdapter::new(1280, 720, false);

        // 1. Non-left (right) click on unfocused window w1's titlebar focuses w1 and consumes both
        //    press and release without leaking any `wl_pointer::button` event to the client.
        let w1_title_x = f64::from(rect1.x + layout1.title_rect.x + 12.0);
        let w1_title_y = f64::from(rect1.y + layout1.bar_rect.y + layout1.bar_rect.height * 0.5);
        let _ = apply_nested_event(
            adapter.translate_cursor_moved(PhysicalPosition::new(w1_title_x, w1_title_y), 10_000),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        let right_press = apply_nested_event(
            adapter.translate_mouse_button(MouseButton::Right, ElementState::Pressed, 20_000),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert!(right_press.ssd_consumed);
        assert_eq!(state.core.focused_window(), Some(w1));
        assert!(state.core.active_grab().is_none());

        let right_release = apply_nested_event(
            adapter.translate_mouse_button(MouseButton::Right, ElementState::Released, 30_000),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert!(right_release.ssd_consumed);
        assert!(ssd_buttons.is_empty());

        pump_mock_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            client.pointer_buttons.is_empty(),
            "non-left SSD press/release must not leak wl_pointer::button events to clients: {:?}",
            client.pointer_buttons
        );

        // 2. Non-grabbing left click on w2's SSD float toggle button toggles floating state on
        //    press and consumes its matching release so zero stray `Released` events leak.
        let float_btn = layout2.float_button.expect("float button must fit");
        let float_x = f64::from(rect2.x + float_btn.x + float_btn.width * 0.5);
        let float_y = f64::from(rect2.y + float_btn.y + float_btn.height * 0.5);
        let _ = apply_nested_event(
            adapter.translate_cursor_moved(PhysicalPosition::new(float_x, float_y), 40_000),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        let float_press = apply_nested_event(
            adapter.translate_mouse_button(MouseButton::Left, ElementState::Pressed, 50_000),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert!(float_press.ssd_consumed);
        assert!(!state.core.window(w2).expect("w2").floating);

        let float_release = apply_nested_event(
            adapter.translate_mouse_button(MouseButton::Left, ElementState::Released, 60_000),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert!(float_release.ssd_consumed);
        assert!(ssd_buttons.is_empty());

        pump_mock_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            client.pointer_buttons.is_empty(),
            "SSD float button press/release must not leak stray wl_pointer::button events: {:?}",
            client.pointer_buttons
        );

        // 3. FocusChanged(false) clears any tracked SSD buttons cleanly.
        ssd_buttons.record_consumed(BTN_LEFT);
        assert!(!ssd_buttons.is_empty());
        let _ = apply_nested_event(
            NestedEvent::FocusChanged(false),
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert!(ssd_buttons.is_empty());
    }

    #[test]
    fn ssd_pointer_obstruction_distinguishes_above_and_below_window_shell_layers() {
        use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
            PanelLayer as ClientLayer, PanelRole as ClientRole,
        };

        let (mut display, mut state) = create_test_state(Size::new(1280, 720));
        let (conn, mut queue, mut client) =
            connect_mock_shell_and_pointer(&mut display, &mut state);
        let qh = queue.handle();
        let compositor = client.compositor.as_ref().expect("compositor").clone();
        let manager = client.manager.as_ref().expect("manager").clone();

        let mut mounted = Vec::new();
        let specs = [
            (
                "bg",
                ClientLayer::Background,
                ClientRole::Panel,
                (0, 0, 1280, 720),
            ),
            (
                "bottom",
                ClientLayer::Bottom,
                ClientRole::Panel,
                (0, 0, 400, 400),
            ),
            ("bar", ClientLayer::Bar, ClientRole::Panel, (0, 0, 1280, 36)),
            (
                "top",
                ClientLayer::Top,
                ClientRole::Panel,
                (100, 100, 200, 200),
            ),
            (
                "overlay",
                ClientLayer::Overlay,
                ClientRole::Panel,
                (500, 100, 200, 200),
            ),
            (
                "hud",
                ClientLayer::Overlay,
                ClientRole::Hud,
                (800, 100, 200, 200),
            ),
        ];
        for (key, layer, role, (x, y, w, h)) in specs {
            let surf = compositor.create_surface(&qh, ());
            let panel = manager.create_panel(&surf, None, role, layer, key.to_owned(), &qh, ());
            panel.set_geometry(x, y, w, h);
            panel.set_visible(1);
            mounted.push((surf, panel));
        }
        pump_mock_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        // Background-only area does NOT obstruct SSD chrome.
        state.pointer_location = (450.0, 500.0).into();
        assert!(!is_ssd_pointer_obstructed(&state));

        // Bottom + Background area does NOT obstruct SSD chrome.
        state.pointer_location = (50.0, 200.0).into();
        assert!(!is_ssd_pointer_obstructed(&state));

        // Bar, Top, and Overlay panels DO obstruct SSD chrome.
        state.pointer_location = (200.0, 16.0).into();
        assert!(is_ssd_pointer_obstructed(&state));

        state.pointer_location = (150.0, 150.0).into();
        assert!(is_ssd_pointer_obstructed(&state));

        state.pointer_location = (550.0, 150.0).into();
        assert!(is_ssd_pointer_obstructed(&state));

        // Click-through HUD overlay does NOT obstruct SSD chrome.
        state.pointer_location = (850.0, 150.0).into();
        assert!(!is_ssd_pointer_obstructed(&state));

        // While a fullscreen window is active, Bar/Top are hidden and do not obstruct, whereas
        // Overlay panels still obstruct.
        let win_id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: win_id });
        state.dispatch(Action::SetFullscreen {
            id: win_id,
            fullscreen: true,
        });
        state.pointer_location = (200.0, 16.0).into();
        assert!(!is_ssd_pointer_obstructed(&state));
        state.pointer_location = (150.0, 150.0).into();
        assert!(!is_ssd_pointer_obstructed(&state));
        state.pointer_location = (550.0, 150.0).into();
        assert!(is_ssd_pointer_obstructed(&state));

        drop(mounted);
    }

    #[test]
    fn synthetic_key_release_clears_held_alt_while_synthetic_press_is_ignored() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let mut hover = SsdHoverState::new();
        let mut ssd_buttons = SsdButtonTracker::new();
        let policy = SsdNegotiationPolicy::default();
        let mut adapter = NestedInputAdapter::new(1280, 720, false);

        // Press AltLeft normally.
        let alt_press = adapter
            .translate_keyboard_input(
                PhysicalKey::Code(KeyCode::AltLeft),
                ElementState::Pressed,
                false,
                false,
                10_000,
            )
            .expect("AltLeft press must translate");
        let _ = apply_nested_event(alt_press, &mut state, &mut hover, &mut ssd_buttons, policy);
        assert!(state.modifiers.alt);
        assert_eq!(adapter.pressed_key_count(), 1);

        // Synthetic key press must be ignored.
        assert!(
            adapter
                .translate_keyboard_input(
                    PhysicalKey::Code(KeyCode::KeyA),
                    ElementState::Pressed,
                    false,
                    true,
                    15_000,
                )
                .is_none()
        );
        assert_eq!(adapter.pressed_key_count(), 1);

        // Synthetic key release (e.g. host Alt+Tab focus loss) must be forwarded so Alt releases
        // cleanly and `pressed_key_count` returns to 0.
        let alt_synth_release = adapter
            .translate_keyboard_input(
                PhysicalKey::Code(KeyCode::AltLeft),
                ElementState::Released,
                false,
                true,
                20_000,
            )
            .expect("synthetic AltLeft release must translate");
        let _ = apply_nested_event(
            alt_synth_release,
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert!(!state.modifiers.alt);
        assert_eq!(adapter.pressed_key_count(), 0);
    }

    #[test]
    fn hidpi_pointer_normalization_and_resize_then_move_ordering() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let mut hover = SsdHoverState::new();
        let mut ssd_buttons = SsdButtonTracker::new();
        let policy = SsdNegotiationPolicy::default();

        // 1. HiDPI physical window (2560x1440) mapped onto 1280x720 logical output: physical
        //    center (1280, 720) normalizes to (0.5, 0.5) -> logical (640, 360).
        let mut adapter = NestedInputAdapter::new(2560, 1440, false);
        let hidpi_move =
            adapter.translate_cursor_moved(PhysicalPosition::new(1280.0, 720.0), 10_000);
        let _ = apply_nested_event(hidpi_move, &mut state, &mut hover, &mut ssd_buttons, policy);
        assert!((state.pointer_location.x - 640.0).abs() < 0.01);
        assert!((state.pointer_location.y - 360.0).abs() < 0.01);

        // 2. Resize-then-move ordering: `translate_resize(1920, 1080)` updates adapter bounds
        //    immediately before subsequent `translate_cursor_moved`, so physical (960, 540)
        //    normalizes to (0.5, 0.5) and maps to (960, 540) after `apply_nested_event(resize)`.
        let resize_ev = adapter.translate_resize(1920, 1080);
        let move_after_resize =
            adapter.translate_cursor_moved(PhysicalPosition::new(960.0, 540.0), 20_000);

        let _ = apply_nested_event(resize_ev, &mut state, &mut hover, &mut ssd_buttons, policy);
        assert_eq!(state.core.output_size(), Size::new(1920, 1080));

        let _ = apply_nested_event(
            move_after_resize,
            &mut state,
            &mut hover,
            &mut ssd_buttons,
            policy,
        );
        assert!((state.pointer_location.x - 960.0).abs() < 0.01);
        assert!((state.pointer_location.y - 540.0).abs() < 0.01);
    }

    #[test]
    fn overview_click_over_floating_window_selects_card_instead_of_ssd_grab() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let win_id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: win_id });
        state.dispatch(Action::ToggleFloating { id: win_id });
        state.dispatch(Action::OpenOverview);
        for _ in 0..120 {
            state.last_tick = state
                .last_tick
                .checked_sub(Duration::from_millis(16))
                .unwrap_or(state.last_tick);
            if !state.tick_animations() {
                break;
            }
        }
        assert!(state.core.is_overview_active());

        let ov_pose = state.visual_pose(win_id).expect("overview pose");
        let vis_w = ov_pose.rect.width * ov_pose.scale;
        let vis_h = ov_pose.rect.height * ov_pose.scale;
        let cx = ov_pose.rect.x + (ov_pose.rect.width - vis_w) * ov_pose.anchor.x + vis_w * 0.5;
        let cy = ov_pose.rect.y + (ov_pose.rect.height - vis_h) * ov_pose.anchor.y + 8.0;

        let adapter = NestedInputAdapter::new(1280, 720, false);
        let mut hover = SsdHoverState::new();
        let mut ssd_buttons = SsdButtonTracker::new();
        let policy = SsdNegotiationPolicy::default();

        let move_ev =
            adapter.translate_cursor_moved(PhysicalPosition::new(f64::from(cx), f64::from(cy)), 1);
        let _ = apply_nested_event(move_ev, &mut state, &mut hover, &mut ssd_buttons, policy);
        assert!(is_ssd_pointer_obstructed(&state));

        let press = adapter.translate_mouse_button(MouseButton::Left, ElementState::Pressed, 2);
        let outcome = apply_nested_event(press, &mut state, &mut hover, &mut ssd_buttons, policy);
        assert!(
            !outcome.ssd_consumed,
            "overview click must not be consumed by SSD chrome"
        );
        assert!(
            state.core.active_grab().is_none(),
            "overview click must not start an SSD window move/resize grab"
        );
        assert!(
            !state.core.is_overview_active(),
            "left click on overview card must select it and exit overview"
        );
        assert_eq!(state.core.focused_window(), Some(win_id));
    }

    #[test]
    fn scale_factor_to_scale_120_converts_and_clamps_cleanly() {
        assert_eq!(scale_factor_to_scale_120(1.0), 120);
        assert_eq!(scale_factor_to_scale_120(1.25), 150);
        assert_eq!(scale_factor_to_scale_120(1.5), 180);
        assert_eq!(scale_factor_to_scale_120(2.0), 240);
        assert_eq!(scale_factor_to_scale_120(0.25), 60);
        assert_eq!(scale_factor_to_scale_120(8.0), 480);
        assert_eq!(scale_factor_to_scale_120(0.0), 120);
        assert_eq!(scale_factor_to_scale_120(-1.5), 120);
        assert_eq!(scale_factor_to_scale_120(f64::NAN), 120);
        assert_eq!(scale_factor_to_scale_120(f64::INFINITY), 120);
    }

    #[test]
    fn scale_factor_changed_updates_output_scale_and_render_spec() {
        let (_display, mut state) = create_test_state(Size::new(2560, 1440));
        let mut hover = SsdHoverState::new();
        let mut ssd_buttons = SsdButtonTracker::new();
        let policy = SsdNegotiationPolicy::default();
        let adapter = NestedInputAdapter::new(2560, 1440, false);

        let scale_ev = adapter.translate_scale_factor_changed(1.25);
        let outcome =
            apply_nested_event(scale_ev, &mut state, &mut hover, &mut ssd_buttons, policy);
        assert!(outcome.needs_redraw);
        assert_eq!(outcome.scale_120_changed, Some(150));

        let primary = state.primary_output().expect("primary output");
        assert_eq!(primary.info.scale_120, 150);
        assert_eq!(primary.logical_size(), Size::new(2048, 1152));
        assert_eq!(state.core.output_size(), Size::new(2048, 1152));

        let spec = build_nested_output_render_spec(&state, (2560, 1440));
        assert!((spec.scale - 1.25).abs() < 1e-4);
        assert_eq!(spec.transform, OutputTransform::Normal);
        assert_eq!(spec.physical_size, (2560, 1440));
        assert_eq!(spec.logical_rect, Rect::new(0.0, 0.0, 2048.0, 1152.0));
        assert!(spec.color_matrix.is_none());
    }

    #[test]
    fn live_monitor_set_scale_transform_and_night_light_populate_nested_render_spec() {
        use kylver_protocol::ipc::NightLightCommand;

        let (_display, mut state) = create_test_state(Size::new(1920, 1080));
        state.monitor_store = crate::monitors::MonitorConfigStore::in_memory();
        let name = state
            .primary_output()
            .expect("primary output")
            .info
            .name
            .clone();

        // Apply live 1.5x fractional scale and 90-degree rotation via MonitorCommand::Set path.
        let updated = state
            .apply_monitor_set(
                &name,
                None,
                None,
                None,
                Some(180),
                Some(1),
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .expect("apply_monitor_set");
        assert_eq!(updated.scale_120, 180);
        assert_eq!(updated.transform, 1);

        // Enable Night Light at 3400K and finish its smooth toggle ramp so effective_kelvin == 3400.
        let _ = state
            .apply_night_light_command(NightLightCommand::Set {
                temperature_k: Some(3400),
                mode: Some("manual".to_owned()),
                start_minute: None,
                end_minute: None,
                latitude_deg: None,
                longitude_deg: None,
                transition_mins: None,
            })
            .expect("night light set");
        let _ = state
            .apply_night_light_command(NightLightCommand::On)
            .expect("night light on");
        let far_future = Instant::now() + Duration::from_secs(5);
        let _ = state.night_light.tick_at(far_future, 0, 0);

        // Matching surface size uses exact logical rect (rotated 1920x1080 @ 1.5x -> 720x1280).
        let spec = build_nested_output_render_spec(&state, (1920, 1080));
        assert!((spec.scale - 1.5).abs() < 1e-4);
        assert_eq!(spec.transform, OutputTransform::Rotate90);
        assert_eq!(spec.logical_rect, Rect::new(0.0, 0.0, 720.0, 1280.0));
        let ctm = spec
            .color_matrix
            .expect("warm Night Light must set shader color_matrix in nested backend");
        assert!(
            ctm[0] > ctm[8],
            "warm 3400K CTM must attenuate blue relative to red: {ctm:?}"
        );

        // Transient physical swapchain mismatch derives logical size cleanly without panicking.
        let transient = build_nested_output_render_spec(&state, (1500, 900));
        assert_eq!(transient.physical_size, (1500, 900));
        assert_eq!(transient.transform, OutputTransform::Rotate90);
        assert_eq!(transient.logical_rect, Rect::new(0.0, 0.0, 600.0, 1000.0));
    }

    #[test]
    fn nested_dpms_render_plan_presents_black_once_then_pauses_until_wake() {
        // Powered on -> render normal Stage B scene.
        assert_eq!(
            plan_nested_dpms_render(true, false, false),
            NestedDpmsRenderAction::RenderScene
        );
        assert_eq!(
            plan_nested_dpms_render(true, true, false),
            NestedDpmsRenderAction::RenderScene
        );

        // Powered off before first black frame -> clear swapchain to solid black.
        assert_eq!(
            plan_nested_dpms_render(false, false, false),
            NestedDpmsRenderAction::RenderBlackClear
        );

        // Powered off after black frame presented -> pause scene redraws completely.
        assert_eq!(
            plan_nested_dpms_render(false, true, false),
            NestedDpmsRenderAction::PauseRedraw
        );

        // Resize or expose while powered off -> re-clear solid black, never render scene.
        assert_eq!(
            plan_nested_dpms_render(false, true, true),
            NestedDpmsRenderAction::RenderBlackClear
        );
    }

    #[test]
    fn nested_dpms_off_wakes_on_qualifying_input_and_ignores_power_key() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-nested-dpms-test".to_owned(),
            Size::new(1280, 720),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        let mut adapter = NestedInputAdapter::new(1280, 720, false);
        let mut ssd_hover = SsdHoverState::default();
        let mut ssd_buttons = SsdButtonTracker::new();
        let ssd_policy = SsdNegotiationPolicy::default();

        // Enter simulated DPMS off.
        state.dispatch(Action::SetDpms(DpmsMode::Off));
        assert!(!state.core.is_dpms_on());

        // Hardware KEY_POWER (evdev 116) must NOT wake DPMS.
        let power_ev = NestedEvent::Input(InputEvent::Keyboard {
            event: NestedKeyboardEvent {
                time_us: 100,
                scancode: 116,
                count: 1,
                state: KeyState::Pressed,
            },
        });
        let power_outcome = apply_nested_event(
            power_ev,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
        );
        assert!(!power_outcome.dpms_woken);
        assert!(!state.core.is_dpms_on());

        // Pointer motion wakes DPMS cleanly back to On and marks redraw.
        let pointer_ev = adapter.translate_cursor_moved(PhysicalPosition::new(320.0, 240.0), 200);
        let pointer_outcome = apply_nested_event(
            pointer_ev,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
        );
        assert!(pointer_outcome.dpms_woken);
        assert!(pointer_outcome.needs_redraw);
        assert!(state.core.is_dpms_on());

        // While locked + DPMS off, a key press wakes DPMS and is swallowed along with its
        // matching release via `DpmsController`, while subsequent keys pass through.
        let mut dpms = DpmsController::new();
        let t0 = Instant::now();
        state.dispatch(Action::LockSession);
        state.dispatch(Action::SetDpms(DpmsMode::Off));
        let _ = dpms.apply_mode(DpmsMode::Off, t0);
        assert!(state.core.is_locked());
        assert!(!state.core.is_dpms_on());

        let key_press = adapter
            .translate_keyboard_input(
                PhysicalKey::Code(KeyCode::KeyA),
                ElementState::Pressed,
                false,
                false,
                300,
            )
            .expect("translate KeyA press");
        let press_outcome = apply_nested_event_with_dpms(
            key_press,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0,
        );
        assert!(press_outcome.dpms_woken);
        assert!(press_outcome.needs_redraw);
        assert!(press_outcome.wake_key_swallowed);
        assert!(state.core.is_dpms_on());

        // Matching release of the swallowed wake key MUST also be swallowed.
        let key_release = adapter
            .translate_keyboard_input(
                PhysicalKey::Code(KeyCode::KeyA),
                ElementState::Released,
                false,
                false,
                310,
            )
            .expect("translate KeyA release");
        let release_outcome = apply_nested_event_with_dpms(
            key_release,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0 + Duration::from_millis(10),
        );
        assert!(!release_outcome.dpms_woken);
        assert!(release_outcome.wake_key_swallowed);

        // Subsequent key press + release passes through cleanly (not swallowed).
        let next_press = adapter
            .translate_keyboard_input(
                PhysicalKey::Code(KeyCode::KeyB),
                ElementState::Pressed,
                false,
                false,
                320,
            )
            .expect("translate KeyB press");
        let next_press_outcome = apply_nested_event_with_dpms(
            next_press,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0 + Duration::from_millis(20),
        );
        assert!(!next_press_outcome.wake_key_swallowed);
        assert!(next_press_outcome.needs_redraw);

        let next_release = adapter
            .translate_keyboard_input(
                PhysicalKey::Code(KeyCode::KeyB),
                ElementState::Released,
                false,
                false,
                330,
            )
            .expect("translate KeyB release");
        let next_release_outcome = apply_nested_event_with_dpms(
            next_release,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0 + Duration::from_millis(30),
        );
        assert!(!next_release_outcome.wake_key_swallowed);
    }

    #[test]
    fn nested_dpms_key_and_button_releases_never_wake_and_release_modifiers_cleanly() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-nested-dpms-release-test".to_owned(),
            Size::new(1280, 720),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        let mut adapter = NestedInputAdapter::new(1280, 720, false);
        let mut ssd_hover = SsdHoverState::default();
        let mut ssd_buttons = SsdButtonTracker::new();
        let ssd_policy = SsdNegotiationPolicy::default();
        let mut dpms = DpmsController::new();
        let t0 = Instant::now();

        // Press Left Alt while awake so `state.modifiers.alt == true`.
        let alt_press = adapter
            .translate_keyboard_input(
                PhysicalKey::Code(KeyCode::AltLeft),
                ElementState::Pressed,
                false,
                false,
                100,
            )
            .expect("translate AltLeft press");
        let _ = apply_nested_event_with_dpms(
            alt_press,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0,
        );
        assert!(state.modifiers.alt);

        // Engage simulated DPMS off while Alt is still physically held.
        state.dispatch(Action::SetDpms(DpmsMode::Off));
        let _ = dpms.apply_mode(DpmsMode::Off, t0);
        assert!(!state.core.is_dpms_on());

        // Releasing Alt while DPMS is off must NOT wake DPMS and must NOT trigger a redraw,
        // yet MUST release the held Alt modifier in `KylverState`.
        let alt_release = adapter
            .translate_keyboard_input(
                PhysicalKey::Code(KeyCode::AltLeft),
                ElementState::Released,
                false,
                false,
                200,
            )
            .expect("translate AltLeft release");
        let alt_rel_outcome = apply_nested_event_with_dpms(
            alt_release,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0 + Duration::from_millis(10),
        );
        assert!(!alt_rel_outcome.dpms_woken);
        assert!(!alt_rel_outcome.needs_redraw);
        assert!(!state.core.is_dpms_on());
        assert!(
            !state.modifiers.alt,
            "non-swallowed KeyState::Released while DPMS off must still clear held modifiers"
        );

        // Pointer button release while DPMS is off must likewise NOT wake DPMS or request redraw.
        let btn_release =
            adapter.translate_mouse_button(MouseButton::Left, ElementState::Released, 250);
        let btn_rel_outcome = apply_nested_event_with_dpms(
            btn_release,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0 + Duration::from_millis(20),
        );
        assert!(!btn_rel_outcome.dpms_woken);
        assert!(!btn_rel_outcome.needs_redraw);
        assert!(!state.core.is_dpms_on());

        // Pointer wake while locked arms the 150 ms grace window: printable key at +200 ms passes
        // through without being swallowed.
        state.dispatch(Action::LockSession);
        let wake_move = adapter.translate_cursor_moved(PhysicalPosition::new(100.0, 100.0), 300);
        let t_wake = t0 + Duration::from_millis(50);
        let wake_outcome = apply_nested_event_with_dpms(
            wake_move,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t_wake,
        );
        assert!(wake_outcome.dpms_woken);
        assert!(state.core.is_dpms_on());
        assert!(dpms.has_pending_wake_key_swallow());

        let after_grace_press = adapter
            .translate_keyboard_input(
                PhysicalKey::Code(KeyCode::KeyA),
                ElementState::Pressed,
                false,
                false,
                500,
            )
            .expect("translate KeyA after grace");
        let after_grace_outcome = apply_nested_event_with_dpms(
            after_grace_press,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t_wake + Duration::from_millis(200),
        );
        assert!(
            !after_grace_outcome.wake_key_swallowed,
            "explicit printable character after 150 ms grace must pass through"
        );
        assert!(after_grace_outcome.needs_redraw);
    }

    #[test]
    fn nested_wait_interval_picks_earliest_idle_logind_or_locker_deadline() {
        use super::compute_nested_wait_interval;

        let base = Duration::from_millis(16);
        assert_eq!(compute_nested_wait_interval(base, &[None, None]), base);
        assert_eq!(
            compute_nested_wait_interval(
                base,
                &[
                    Some(Duration::from_millis(200)),
                    Some(Duration::from_millis(5)),
                    Some(Duration::from_millis(12)),
                ],
            ),
            Duration::from_millis(5)
        );
    }

    #[test]
    fn nested_adapter_translates_touch_phases_and_pinch_gestures_with_nan_safety() {
        use smithay::backend::input::{
            AbsolutePositionEvent, GestureBeginEvent, GestureEndEvent, GesturePinchUpdateEvent,
            TouchEvent,
        };
        use winit::event::TouchPhase;

        let mut adapter = NestedInputAdapter::new(1000, 500, false);

        // Touch Started -> TouchDown with normalized coordinates and slot mapping.
        let down = adapter.translate_touch_parts(
            7,
            TouchPhase::Started,
            PhysicalPosition::new(250.0, 125.0),
            10_000,
        );
        match down {
            NestedEvent::Input(InputEvent::TouchDown { event }) => {
                assert_eq!(event.slot(), winit_touch_id_to_slot(7));
                assert!((event.x_transformed(1000) - 250.0).abs() < 1e-6);
                assert!((event.y_transformed(500) - 125.0).abs() < 1e-6);
            }
            other => panic!("expected TouchDown, got {other:?}"),
        }

        // Touch Moved with NaN coordinates sanitizes to (0.0, 0.0).
        let moved = adapter.translate_touch_parts(
            7,
            TouchPhase::Moved,
            PhysicalPosition::new(f64::NAN, 250.0),
            20_000,
        );
        match moved {
            NestedEvent::Input(InputEvent::TouchMotion { event }) => {
                assert_eq!(event.slot(), winit_touch_id_to_slot(7));
                assert!((event.x_transformed(1000) - 0.0).abs() < 1e-6);
                assert!((event.y_transformed(500) - 250.0).abs() < 1e-6);
            }
            other => panic!("expected TouchMotion, got {other:?}"),
        }

        // Touch Ended -> TouchUp, Cancelled -> TouchCancel.
        match adapter.translate_touch_parts(
            7,
            TouchPhase::Ended,
            PhysicalPosition::new(250.0, 250.0),
            30_000,
        ) {
            NestedEvent::Input(InputEvent::TouchUp { event }) => {
                assert_eq!(event.slot(), winit_touch_id_to_slot(7));
            }
            other => panic!("expected TouchUp, got {other:?}"),
        }
        match adapter.translate_touch_parts(
            9,
            TouchPhase::Cancelled,
            PhysicalPosition::new(0.0, 0.0),
            40_000,
        ) {
            NestedEvent::Input(InputEvent::TouchCancel { event }) => {
                assert_eq!(event.slot(), winit_touch_id_to_slot(9));
            }
            other => panic!("expected TouchCancel, got {other:?}"),
        }

        // PinchGesture: Started -> Moved(+0.25) -> Moved(NaN ignored) -> Moved(-5.0 clamped) -> Cancelled.
        match adapter.translate_pinch_gesture(0.0, TouchPhase::Started, 50_000) {
            NestedEvent::Input(InputEvent::GesturePinchBegin { event }) => {
                assert_eq!(event.fingers(), 2);
            }
            other => panic!("expected GesturePinchBegin, got {other:?}"),
        }
        match adapter.translate_pinch_gesture(0.25, TouchPhase::Moved, 60_000) {
            NestedEvent::Input(InputEvent::GesturePinchUpdate { event }) => {
                assert!((event.scale() - 1.25).abs() < 1e-6);
            }
            other => panic!("expected GesturePinchUpdate, got {other:?}"),
        }
        match adapter.translate_pinch_gesture(f64::NAN, TouchPhase::Moved, 70_000) {
            NestedEvent::Input(InputEvent::GesturePinchUpdate { event }) => {
                assert!((event.scale() - 1.25).abs() < 1e-6);
            }
            other => panic!("expected GesturePinchUpdate after NaN, got {other:?}"),
        }
        match adapter.translate_pinch_gesture(-5.0, TouchPhase::Moved, 80_000) {
            NestedEvent::Input(InputEvent::GesturePinchUpdate { event }) => {
                assert!((event.scale() - 0.01).abs() < 1e-6);
            }
            other => panic!("expected clamped GesturePinchUpdate, got {other:?}"),
        }
        match adapter.translate_pinch_gesture(0.0, TouchPhase::Cancelled, 90_000) {
            NestedEvent::Input(InputEvent::GesturePinchEnd { event }) => {
                assert!(event.cancelled());
            }
            other => panic!("expected cancelled GesturePinchEnd, got {other:?}"),
        }
        // Subsequent pinch starts fresh at scale 1.0 + 0.5 = 1.5 and ends uncancelled.
        let _ = adapter.translate_pinch_gesture(0.0, TouchPhase::Started, 100_000);
        match adapter.translate_pinch_gesture(0.5, TouchPhase::Moved, 110_000) {
            NestedEvent::Input(InputEvent::GesturePinchUpdate { event }) => {
                assert!((event.scale() - 1.5).abs() < 1e-6);
            }
            other => panic!("expected reset GesturePinchUpdate, got {other:?}"),
        }
        match adapter.translate_pinch_gesture(0.0, TouchPhase::Ended, 120_000) {
            NestedEvent::Input(InputEvent::GesturePinchEnd { event }) => {
                assert!(!event.cancelled());
            }
            other => panic!("expected uncancelled GesturePinchEnd, got {other:?}"),
        }
    }

    #[test]
    fn nested_touch_and_pinch_honor_dpms_wake_lockscreen_and_wl_touch_framing() {
        use std::os::unix::net::UnixStream;

        use wayland_client::{
            Connection, Dispatch, QueueHandle, WEnum,
            protocol::{
                wl_compositor::WlCompositor,
                wl_pointer::{self, WlPointer},
                wl_registry::{self, WlRegistry},
                wl_seat::{self, WlSeat},
                wl_surface::WlSurface,
                wl_touch::{self, WlTouch},
            },
        };
        use wayland_protocols::{
            wp::pointer_gestures::zv1::client::{
                zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
                zwp_pointer_gestures_v1::{self, ZwpPointerGesturesV1},
            },
            xdg::shell::client::{
                xdg_surface::{self, XdgSurface},
                xdg_toplevel::{self, XdgToplevel},
                xdg_wm_base::{self, XdgWmBase},
            },
        };
        use winit::event::TouchPhase;

        use crate::state::ClientState;

        #[derive(Default)]
        struct TestClient {
            compositor: Option<WlCompositor>,
            wm_base: Option<XdgWmBase>,
            seat: Option<WlSeat>,
            pointer: Option<WlPointer>,
            touch: Option<WlTouch>,
            gestures: Option<ZwpPointerGesturesV1>,
            pinch: Option<ZwpPointerGesturePinchV1>,
            touch_downs: usize,
            touch_ups: usize,
            touch_frames: usize,
            pinch_begins: usize,
            pinch_scales: Vec<f64>,
            pinch_ends: Vec<i32>,
        }

        impl Dispatch<WlRegistry, ()> for TestClient {
            fn event(
                st: &mut Self,
                reg: &WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            st.compositor =
                                Some(reg.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                        }
                        "xdg_wm_base" => {
                            st.wm_base =
                                Some(reg.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()));
                        }
                        "wl_seat" => {
                            st.seat = Some(reg.bind::<WlSeat, _, _>(name, version.min(9), qh, ()));
                        }
                        "zwp_pointer_gestures_v1" => {
                            st.gestures = Some(reg.bind::<ZwpPointerGesturesV1, _, _>(
                                name,
                                version.min(3),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSurface, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &WlSurface,
                _: wayland_client::protocol::wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for TestClient {
            fn event(
                _: &mut Self,
                wm: &XdgWmBase,
                ev: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for TestClient {
            fn event(
                _: &mut Self,
                xdg: &XdgSurface,
                ev: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSeat, ()> for TestClient {
            fn event(
                st: &mut Self,
                seat: &WlSeat,
                ev: wl_seat::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_seat::Event::Capabilities {
                    capabilities: WEnum::Value(caps),
                } = ev
                {
                    if caps.contains(wl_seat::Capability::Pointer) && st.pointer.is_none() {
                        st.pointer = Some(seat.get_pointer(qh, ()));
                    }
                    if caps.contains(wl_seat::Capability::Touch) && st.touch.is_none() {
                        st.touch = Some(seat.get_touch(qh, ()));
                    }
                }
            }
        }
        impl Dispatch<WlPointer, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &WlPointer,
                _: wl_pointer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlTouch, ()> for TestClient {
            fn event(
                st: &mut Self,
                _: &WlTouch,
                ev: wl_touch::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    wl_touch::Event::Down { .. } => st.touch_downs += 1,
                    wl_touch::Event::Up { .. } => st.touch_ups += 1,
                    wl_touch::Event::Frame => st.touch_frames += 1,
                    _ => {}
                }
            }
        }
        impl Dispatch<ZwpPointerGesturesV1, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &ZwpPointerGesturesV1,
                _: zwp_pointer_gestures_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ZwpPointerGesturePinchV1, ()> for TestClient {
            fn event(
                st: &mut Self,
                _: &ZwpPointerGesturePinchV1,
                ev: zwp_pointer_gesture_pinch_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    zwp_pointer_gesture_pinch_v1::Event::Begin { .. } => st.pinch_begins += 1,
                    zwp_pointer_gesture_pinch_v1::Event::Update { scale, .. } => {
                        st.pinch_scales.push(scale);
                    }
                    zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
                        st.pinch_ends.push(cancelled);
                    }
                    _ => {}
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-nested-touch-pinch-test".to_owned(),
            Size::new(1000, 600),
            true,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;

        let (srv, cli_sock) = UnixStream::pair().expect("pair");
        let _server_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(cli_sock).expect("conn");
        let mut queue = conn.new_event_queue::<TestClient>();
        let qh = queue.handle();
        let mut cli = TestClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<TestClient>,
                    cli: &mut TestClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(g) = queue.prepare_read() {
                    let _ = g.read();
                }
                let _ = queue.dispatch_pending(cli);
            }
        };
        pump(&mut display, &mut state, &conn, &mut queue, &mut cli);

        let comp = cli.compositor.clone().expect("wl_compositor");
        let wm = cli.wm_base.clone().expect("xdg_wm_base");
        let ptr = cli.pointer.clone().expect("wl_pointer");
        let gest = cli.gestures.clone().expect("zwp_pointer_gestures_v1");
        cli.pinch = Some(gest.get_pinch_gesture(&ptr, &qh, ()));
        let surf = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surf, &qh, ());
        let _top = xdg.get_toplevel(&qh, ());
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut cli);

        let win_id = *state.windows.keys().next().expect("window id");
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(0.0, 0.0, 1000.0, 600.0),
        });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        let mut adapter = NestedInputAdapter::new(1000, 600, false);
        let mut ssd_hover = SsdHoverState::default();
        let mut ssd_buttons = SsdButtonTracker::new();
        let ssd_policy = SsdNegotiationPolicy::default();
        let mut dpms = DpmsController::new();
        let t0 = Instant::now();

        // Focus pointer over the window so pinch gestures have a focused pointer surface.
        let move_ev = adapter.translate_cursor_moved(PhysicalPosition::new(500.0, 300.0), 1_000);
        let _ = apply_nested_event_with_dpms(
            move_ev,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0,
        );
        pump(&mut display, &mut state, &conn, &mut queue, &mut cli);

        // Turn DPMS off: TouchUp, TouchMotion, and GesturePinchUpdate must NOT wake DPMS
        // (preventing resting-finger jitter from waking a sleeping display), whereas TouchDown
        // MUST wake DPMS and deliver both wl_touch::down and wl_touch::frame.
        state.dispatch(Action::SetDpms(DpmsMode::Off));
        let _ = dpms.apply_mode(DpmsMode::Off, t0);
        for (non_wake_ev, offset_ms) in [
            (
                adapter.translate_touch_parts(
                    1,
                    TouchPhase::Ended,
                    PhysicalPosition::new(500.0, 300.0),
                    2_000,
                ),
                5,
            ),
            (
                adapter.translate_touch_parts(
                    1,
                    TouchPhase::Moved,
                    PhysicalPosition::new(502.0, 301.0),
                    2_100,
                ),
                6,
            ),
            (
                adapter.translate_pinch_gesture(0.05, TouchPhase::Moved, 2_200),
                7,
            ),
        ] {
            let outcome = apply_nested_event_with_dpms(
                non_wake_ev,
                &mut state,
                &mut ssd_hover,
                &mut ssd_buttons,
                ssd_policy,
                &mut dpms,
                t0 + Duration::from_millis(offset_ms),
            );
            assert!(!outcome.dpms_woken);
            assert!(!state.core.is_dpms_on());
        }

        let touch_down = adapter.translate_touch_parts(
            1,
            TouchPhase::Started,
            PhysicalPosition::new(500.0, 300.0),
            3_000,
        );
        let down_outcome = apply_nested_event_with_dpms(
            touch_down,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0 + Duration::from_millis(10),
        );
        assert!(down_outcome.dpms_woken);
        assert!(state.core.is_dpms_on());

        let touch_up = adapter.translate_touch_parts(
            1,
            TouchPhase::Ended,
            PhysicalPosition::new(500.0, 300.0),
            4_000,
        );
        let _ = apply_nested_event_with_dpms(
            touch_up,
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0 + Duration::from_millis(15),
        );
        pump(&mut display, &mut state, &conn, &mut queue, &mut cli);
        assert_eq!(cli.touch_downs, 1);
        assert_eq!(cli.touch_ups, 1);
        assert!(cli.touch_frames >= 2);

        // Unlocked PinchGesture forwards begin -> update(scale = 1.25) -> end(cancelled = 0).
        for ev in [
            adapter.translate_pinch_gesture(0.0, TouchPhase::Started, 5_000),
            adapter.translate_pinch_gesture(0.25, TouchPhase::Moved, 6_000),
            adapter.translate_pinch_gesture(0.0, TouchPhase::Ended, 7_000),
        ] {
            let _ = apply_nested_event_with_dpms(
                ev,
                &mut state,
                &mut ssd_hover,
                &mut ssd_buttons,
                ssd_policy,
                &mut dpms,
                t0 + Duration::from_millis(20),
            );
        }
        pump(&mut display, &mut state, &conn, &mut queue, &mut cli);
        assert_eq!(cli.pinch_begins, 1);
        assert_eq!(cli.pinch_scales.len(), 1);
        assert!(
            (cli.pinch_scales[0] - 1.25).abs() < 1e-4,
            "expected scale 1.25, got {}",
            cli.pinch_scales[0]
        );
        assert_eq!(cli.pinch_ends, vec![0]);

        // Losing host window focus mid-pinch MUST cancel the active pinch cleanly
        // (`end(cancelled = 1)` delivered and gesture owner cleared so future pinches work).
        let _ = apply_nested_event_with_dpms(
            adapter.translate_pinch_gesture(0.0, TouchPhase::Started, 7_500),
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0 + Duration::from_millis(25),
        );
        let _ = apply_nested_event_with_dpms(
            NestedEvent::FocusChanged(false),
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0 + Duration::from_millis(26),
        );
        pump(&mut display, &mut state, &conn, &mut queue, &mut cli);
        assert_eq!(cli.pinch_begins, 2);
        assert_eq!(
            cli.pinch_ends,
            vec![0, 1],
            "FocusChanged(false) mid-pinch must emit end(cancelled = 1)"
        );

        // Verify GesturePinchBegin wakes DPMS while off and starts cleanly after prior cancel.
        state.dispatch(Action::SetDpms(DpmsMode::Off));
        let _ = dpms.apply_mode(DpmsMode::Off, t0 + Duration::from_millis(27));
        let pinch_wake_outcome = apply_nested_event_with_dpms(
            adapter.translate_pinch_gesture(0.0, TouchPhase::Started, 7_700),
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0 + Duration::from_millis(28),
        );
        assert!(pinch_wake_outcome.dpms_woken);
        assert!(state.core.is_dpms_on());
        let _ = apply_nested_event_with_dpms(
            adapter.translate_pinch_gesture(0.0, TouchPhase::Ended, 7_800),
            &mut state,
            &mut ssd_hover,
            &mut ssd_buttons,
            ssd_policy,
            &mut dpms,
            t0 + Duration::from_millis(29),
        );
        pump(&mut display, &mut state, &conn, &mut queue, &mut cli);
        assert_eq!(cli.pinch_begins, 3);
        assert_eq!(cli.pinch_ends, vec![0, 1, 0]);

        // Locked session MUST suppress all pinch forwarding to pre-lock clients.
        state.dispatch(Action::LockSession);
        for ev in [
            adapter.translate_pinch_gesture(0.0, TouchPhase::Started, 8_000),
            adapter.translate_pinch_gesture(0.2, TouchPhase::Moved, 9_000),
            adapter.translate_pinch_gesture(0.0, TouchPhase::Ended, 10_000),
        ] {
            let _ = apply_nested_event_with_dpms(
                ev,
                &mut state,
                &mut ssd_hover,
                &mut ssd_buttons,
                ssd_policy,
                &mut dpms,
                t0 + Duration::from_millis(30),
            );
        }
        pump(&mut display, &mut state, &conn, &mut queue, &mut cli);
        assert_eq!(cli.pinch_begins, 3, "locked pinch must never reach client");
    }

    #[test]
    fn nested_scene_cursor_generation_sync_reloads_on_input_config_change() {
        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-nested-cursor-gen-test".to_owned(),
            Size::new(640, 480),
            true,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;

        // Initial sync settles cleanly; repeating with unchanged generation returns false.
        let _ = scene.sync_cursor_generation(&state);
        assert!(!scene.sync_cursor_generation(&state));

        // Mutating cursor size bumps `state.cursor_generation()` and triggers reload/redraw.
        let prev_gen = state.cursor_generation();
        let next_size = if state.effective_cursor_config().1 == 36 {
            40
        } else {
            36
        };
        let _ = state
            .update_input_override(|ov| {
                ov.cursor.get_or_insert_with(Default::default).size = Some(next_size);
            })
            .expect("update cursor size");
        assert!(state.cursor_generation() > prev_gen);
        assert!(
            scene.sync_cursor_generation(&state),
            "sync_cursor_generation must return true when state.cursor_generation() advances"
        );
        assert!(!scene.sync_cursor_generation(&state));
    }
}
