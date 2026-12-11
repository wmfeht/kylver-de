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
use kylver_core::Size;
use kylver_gpu::{GpuError, MemfdPanelHost, VulkanHostContext};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::{PanelLayer, PanelRole};
use kylver_ssd::SsdNegotiationPolicy;
use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisRelativeDirection, AxisSource, ButtonState, Device,
        DeviceCapability, Event, InputBackend, InputEvent, KeyState, KeyboardKeyEvent, Keycode,
        PointerAxisEvent, PointerButtonEvent, PointerMotionAbsoluteEvent, UnusedEvent,
    },
    desktop::PopupManager,
    reexports::{
        wayland_server::Display,
        winit::{
            application::ApplicationHandler,
            dpi::{LogicalSize, PhysicalPosition},
            event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
            event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
            keyboard::{NativeKeyCode, PhysicalKey},
            platform::{
                pump_events::{EventLoopExtPumpEvents, PumpStatus},
                scancode::PhysicalKeyExtScancode,
            },
            raw_window_handle::{HasWindowHandle, RawWindowHandle},
            window::{CursorIcon, Window, WindowAttributes, WindowId as WinitWindowId},
        },
    },
};
use tracing::{debug, info, warn};

use crate::{
    CompositorConfig, SdNotifyGuard,
    backend::scene::{StageBRenderOptions, StageBSceneHost},
    dbus::DbusBridge,
    ipc::{IpcServer, resolve_control_socket_path},
    shell_protocol::spawn_trusted_shell,
    ssd_input::{
        SsdCursorIcon, SsdHoverState, SsdPointerOutcome, hit_test_windows_ssd_with_policy,
        route_ssd_button_press_with_policy,
    },
    state::{ClientState, KylverState},
    syncobj::{SyncobjInitStatus, open_drm_device_fd},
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
            DeviceCapability::Keyboard | DeviceCapability::Pointer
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
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;

    type TouchDownEvent = UnusedEvent;
    type TouchUpEvent = UnusedEvent;
    type TouchMotionEvent = UnusedEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;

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
    /// Host window close button or WM close signal was triggered.
    CloseRequested,
    /// Host requested a repaint.
    RedrawRequested,
    /// Host window keyboard focus changed.
    FocusChanged(bool),
    /// Translated input event ready for [`KylverState::handle_input_event`].
    Input(InputEvent<NestedInputBackend>),
}

/// Outcome returned by [`apply_nested_event`] describing side effects for the nested event loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NestedEventOutcome {
    /// Whether the nested compositor should render a fresh frame.
    pub needs_redraw: bool,
    /// Clamped non-zero `(width, height)` if the host window was resized and the `wgpu::Surface`
    /// must be reconfigured.
    pub resized: Option<(u32, u32)>,
    /// Updated SSD cursor icon when pointer hover transitioned over window chrome.
    pub ssd_cursor_icon: Option<SsdCursorIcon>,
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

/// Stateful, display-independent adapter translating `winit::event::WindowEvent`s into
/// [`NestedEvent`]s suitable for [`KylverState::handle_input_event`].
#[derive(Debug, Clone)]
pub struct NestedInputAdapter {
    window_width: u32,
    window_height: u32,
    is_x11: bool,
    key_counter: u32,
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
            WindowEvent::ScaleFactorChanged { .. } | WindowEvent::RedrawRequested => {
                Some(NestedEvent::RedrawRequested)
            }
            WindowEvent::CloseRequested => Some(NestedEvent::CloseRequested),
            WindowEvent::Focused(focused) => Some(NestedEvent::FocusChanged(*focused)),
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

    /// Translates a keyboard key press/release into [`NestedEvent::Input`], ignoring synthetic
    /// events, key repeats, and unmapped physical keys.
    pub fn translate_keyboard_input(
        &mut self,
        physical_key: PhysicalKey,
        state: ElementState,
        repeat: bool,
        is_synthetic: bool,
        time_us: u64,
    ) -> Option<NestedEvent> {
        if is_synthetic || repeat {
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
}

/// Applies a translated [`NestedEvent`] to [`KylverState`] and [`SsdHoverState`], routing SSD
/// hover updates and left-button chrome actions while respecting active grabs, `Mod+Drag`, popups,
/// and obstructing shell panels.
pub fn apply_nested_event(
    event: NestedEvent,
    state: &mut KylverState,
    ssd_hover: &mut SsdHoverState,
    ssd_policy: SsdNegotiationPolicy,
) -> NestedEventOutcome {
    let mut outcome = NestedEventOutcome::default();

    match event {
        NestedEvent::CloseRequested => {
            state.should_quit = true;
        }
        NestedEvent::Resized { width, height } => {
            let clamped_w = width.max(1);
            let clamped_h = height.max(1);
            let logical_w = i32::try_from(clamped_w).unwrap_or(i32::MAX);
            let logical_h = i32::try_from(clamped_h).unwrap_or(i32::MAX);
            state.resize_output(Size::new(logical_w, logical_h));
            outcome.resized = Some((clamped_w, clamped_h));
            outcome.needs_redraw = true;
        }
        NestedEvent::RedrawRequested => {
            outcome.needs_redraw = true;
        }
        NestedEvent::FocusChanged(focused) => {
            if !focused && ssd_hover.clear() {
                outcome.needs_redraw = true;
                outcome.ssd_cursor_icon = Some(SsdCursorIcon::Default);
            }
        }
        NestedEvent::Input(input) => {
            outcome.needs_redraw = true;
            match input {
                InputEvent::PointerMotionAbsolute { .. } => {
                    state.handle_input_event::<NestedInputBackend>(input);
                    let hover_changed = if is_ssd_pointer_obstructed(state) {
                        ssd_hover.clear()
                    } else {
                        let px = state.pointer_location.x as f32;
                        let py = state.pointer_location.y as f32;
                        let hit = hit_test_windows_ssd_with_policy(state, px, py, ssd_policy);
                        ssd_hover.update(hit)
                    };
                    if hover_changed {
                        outcome.ssd_cursor_icon = Some(ssd_hover.cursor_icon());
                    }
                }
                InputEvent::PointerButton { event } => {
                    let mod_held = state.modifiers.alt || state.modifiers.logo;
                    if event.state() == ButtonState::Pressed
                        && event.button_code() == BTN_LEFT
                        && !mod_held
                        && !is_ssd_pointer_obstructed(state)
                    {
                        let px = state.pointer_location.x as f32;
                        let py = state.pointer_location.y as f32;
                        if let SsdPointerOutcome::HandledAction {
                            window_id,
                            action,
                            close_window,
                            ..
                        } = route_ssd_button_press_with_policy(state, px, py, true, ssd_policy)
                        {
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
                    state.handle_input_event::<NestedInputBackend>(InputEvent::PointerButton {
                        event,
                    });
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
    if state.core.active_grab().is_some() || state.has_popup_grab() || state.dnd_active {
        return true;
    }

    let px = state.pointer_location.x;
    let py = state.pointer_location.y;
    let has_fullscreen = state.core.has_active_fullscreen();

    // 1. Visible shell panels layered above managed windows (`Overlay`, `Top`, `Bar`).
    //    `Background` and `Bottom` panels sit behind windows and must not block SSD chrome.
    for panel in state.shell.visible_panels_front_to_back() {
        if panel.role == PanelRole::Hud {
            continue;
        }
        if matches!(panel.layer, PanelLayer::Background | PanelLayer::Bottom) {
            continue;
        }
        if has_fullscreen && panel.layer != PanelLayer::Overlay {
            continue;
        }
        if panel.geometry.contains(px, py) {
            return true;
        }
    }

    // 2. Alive X11 override-redirect windows (menus, tooltips, dropdowns).
    for or_win in state.override_redirect_windows.iter().rev() {
        if !or_win.alive() || or_win.wl_surface().is_none() {
            continue;
        }
        let geo = or_win.geometry();
        if px >= f64::from(geo.loc.x)
            && py >= f64::from(geo.loc.y)
            && px < f64::from(geo.loc.x + geo.size.w.max(1))
            && py < f64::from(geo.loc.y + geo.size.h.max(1))
        {
            return true;
        }
    }

    // 3. Active native Wayland `xdg_popup` surfaces.
    for win in state.core.windows_back_to_front() {
        let Some(ManagedWindow::Wayland(toplevel)) = state.windows.get(&win.id) else {
            continue;
        };
        let pose = state.visual_pose(win.id).unwrap_or(win.desired_pose);
        let win_x = pose.rect.x.round() as i32;
        let win_y = pose.rect.y.round() as i32;
        for (popup, popup_loc) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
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

/// Synchronizes Vulkan-driven `zwp_linux_dmabuf_v1` and `wp_linux_drm_syncobj_manager_v1` globals
/// against the active [`VulkanHostContext`] (used on startup and after `GPU_LOST` recovery).
fn sync_vulkan_protocols(
    state: &mut KylverState,
    ctx: &VulkanHostContext,
) -> (bool, SyncobjInitStatus) {
    let render_node = probe_nested_drm_render_node(ctx);
    let render_node_rdev = render_node.as_ref().map(|(_, rdev)| *rdev);
    let dmabuf_advertised =
        state.init_dmabuf_from_vulkan(ctx.drm_format_modifiers(), None, render_node_rdev);

    let syncobj_status = if ctx.supports_explicit_sync() {
        let drm_fd = render_node
            .as_ref()
            .and_then(|(path, _)| match open_drm_device_fd(path) {
                Ok(fd) => Some(fd),
                Err(err) => {
                    debug!(
                        path = %path.display(),
                        error = %err,
                        "failed to open DRM render node for nested linux-drm-syncobj-v1"
                    );
                    None
                }
            });
        if state.has_drm_syncobj() {
            if let Some(fd) = drm_fd {
                let _ = state.update_drm_syncobj_device(fd);
            }
            SyncobjInitStatus::AlreadyAdvertised
        } else {
            state.init_drm_syncobj(drm_fd, true)
        }
    } else {
        state.init_drm_syncobj(None, false)
    };

    (dmabuf_advertised, syncobj_status)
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

    fn reconfigure(&mut self, ctx: &VulkanHostContext) {
        if let Some(ref surface) = self.surface {
            let caps = surface.get_capabilities(ctx.adapter());
            if let Ok(updated) =
                build_nested_surface_config(&caps, self.config.width, self.config.height)
            {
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

/// Recovers the nested Stage B GPU stack after `GPU_LOST`: drops the old `wgpu::Surface`, resets
/// `StageBSceneHost` + `MemfdPanelHost`, recreates and reconfigures `wgpu::Surface`, re-syncs
/// Vulkan `zwp_linux_dmabuf_v1` / `linux-drm-syncobj-v1`, and broadcasts `gpu_reset` to
/// `kylver-shell`.
fn recover_nested_gpu(
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
    scene: &mut StageBSceneHost,
    surface_host: &mut NestedSurfaceHost,
    window: &Arc<Window>,
    recovery: &mut SurfaceRecoveryState,
) -> anyhow::Result<()> {
    warn!("initiating Stage B nested GPU_LOST recovery");
    // Drop the old surface first so its swapchain releases cleanly before `VkDevice` teardown.
    surface_host.drop_surface();

    scene
        .reset_for_gpu_lost(panel_host)
        .context("failed to reset StageBSceneHost and VulkanHostContext after GPU_LOST")?;

    let phys = window.inner_size();
    surface_host
        .recreate(panel_host.context(), window, phys.width, phys.height)
        .context("failed to recreate nested wgpu::Surface after GPU_LOST")?;

    let (dmabuf_advertised, syncobj_status) = sync_vulkan_protocols(state, panel_host.context());
    state.shell.send_gpu_reset();
    recovery.record_gpu_reset();

    info!(
        adapter = %panel_host.context().capabilities().adapter_name,
        surface_format = ?surface_host.format(),
        dmabuf_advertised,
        ?syncobj_status,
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
    let mut display: Display<KylverState> =
        Display::new().context("failed to create Wayland display")?;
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

    let mut state = KylverState::new(
        display_handle,
        socket_name.clone(),
        initial_size,
        true,
        config.layouts_dir.as_deref(),
        config.workflows_dir.as_deref(),
        config.active_layout.as_deref(),
    )?;

    let (dmabuf_advertised, syncobj_status) =
        sync_vulkan_protocols(&mut state, panel_host.context());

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

    let mut dbus_bridge = DbusBridge::try_start(&state);

    if let Some(path) = config.ready_file.as_deref() {
        write_ready_file(path, &socket_name)?;
    }

    let mut _shell_child = None;
    if config.spawn_shell {
        match spawn_trusted_shell(&display.handle(), None, &socket_name) {
            Ok((_client, child)) => {
                _shell_child = Some(child);
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to spawn trusted kylver-shell; continuing without shell chrome"
                );
            }
        }
    }

    let caps = panel_host.context().capabilities();
    info!(
        wayland_display = %socket_name,
        control_socket = ?ipc_server.as_ref().map(IpcServer::socket_path),
        adapter = %caps.adapter_name,
        software_vulkan = caps.is_software_rasterizer,
        surface_format = ?surface_host.format(),
        width = initial_size.width,
        height = initial_size.height,
        dmabuf_advertised,
        ?syncobj_status,
        active_layout = %state.layout_registry.active_id(),
        luau_layout_loaded = state.layout_registry.is_plugin_loaded(),
        workflows = ?state.workflow_registry.loaded_ids(),
        "kylver Stage B nested dev compositor started (Mod+Return: terminal, Mod+W: close, Mod+Arrows/Mod+Shift+HJKL: resize, Mod+LeftDrag: move/swap, Mod+RightDrag: resize, Mod+F: float, Mod+Tab: focus, Mod+Shift+E: quit)"
    );
    crate::spawn_initial_command(&config.spawn_command, &socket_name);
    let _sd_notify = SdNotifyGuard::notify_ready(&format!(
        "kylver nested compositor listening on {socket_name}"
    ));

    let mut clients = Vec::new();
    let mut input_adapter = NestedInputAdapter::new(initial_w, initial_h, is_x11);
    let mut pending_events = Vec::with_capacity(32);
    let mut surface_recovery = SurfaceRecoveryState::new();
    let mut needs_redraw = true;

    while !state.should_quit {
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
            let outcome = apply_nested_event(event, &mut state, &mut scene.ssd_hover, ssd_policy);
            if outcome.needs_redraw {
                needs_redraw = true;
            }
            if let Some((w, h)) = outcome.resized {
                surface_host.resize(panel_host.context(), w, h);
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

        // Accept any pending Wayland client connections.
        while let Some(stream) = listener.accept().context("Wayland socket accept failed")? {
            match display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))
            {
                Ok(client) => clients.push(client),
                Err(err) => warn!(error = %err, "failed to insert Wayland client"),
            }
        }

        display
            .dispatch_clients(&mut state)
            .context("Wayland client dispatch failed")?;

        if let Some(ref mut xw) = xwayland {
            xw.dispatch(&mut state);
        }

        // Reclaim GPU textures immediately for destroyed client `wl_buffer` objects.
        let evicted = state.take_evicted_client_buffers();
        scene.evict_client_buffers(&evicted);

        if let Some(ref mut srv) = ipc_server
            && srv.poll(&mut state)
        {
            needs_redraw = true;
        }

        if dbus_bridge.poll(&mut state) {
            needs_redraw = true;
        }

        if state.take_needs_redraw() {
            needs_redraw = true;
        }

        let animating = state.tick_animations();
        if state.take_needs_redraw() {
            needs_redraw = true;
        }

        let should_render = needs_redraw
            || animating
            || state.shell.has_pending_commits()
            || state.shell.any_wants_next_frame()
            || scene.has_active_crossfades();

        let mut trigger_gpu_lost = panel_host.gpu_lost();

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
                        wgpu::CurrentSurfaceTexture::Validation => SurfaceAcquireIssue::Validation,
                        wgpu::CurrentSurfaceTexture::Success(_)
                        | wgpu::CurrentSurfaceTexture::Suboptimal(_) => unreachable!(),
                    };
                    match surface_recovery.record_acquire_issue(issue, panel_host.gpu_lost()) {
                        SurfaceAcquireAction::Reconfigure => {
                            debug!(?issue, "nested wgpu::Surface outdated; reconfiguring");
                            let phys = window.inner_size();
                            if phys.width > 0 && phys.height > 0 {
                                surface_host.resize(panel_host.context(), phys.width, phys.height);
                            }
                            surface_host.reconfigure(panel_host.context());
                            surface_recovery.record_reconfigured();
                            needs_redraw = true;
                        }
                        SurfaceAcquireAction::RecreateSurface => {
                            warn!(?issue, "nested wgpu::Surface lost; recreating surface");
                            let phys = window.inner_size();
                            if let Err(err) = surface_host.recreate(
                                panel_host.context(),
                                &window,
                                phys.width,
                                phys.height,
                            ) {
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
                    state.shell.flush_frame_dones();
                    None
                }
            };

            if let Some((frame, suboptimal)) = acquired {
                let frame_view = frame
                    .texture
                    .create_view(&wgpu::TextureViewDescriptor::default());
                let render_res = scene.render_frame_into_view(
                    &mut state,
                    &mut panel_host,
                    &frame_view,
                    Some(&frame.texture),
                    surface_host.format(),
                    surface_host.size(),
                    StageBRenderOptions {
                        include_cursor: false,
                        exclude_capture_ui: false,
                        only_window: None,
                    },
                );
                drop(frame_view);

                match render_res {
                    Ok(_report) => {
                        window.pre_present_notify();
                        panel_host.context().queue().present(frame);
                        state.send_frame_callbacks();
                        state.shell.flush_frame_dones();
                        if suboptimal {
                            surface_host.reconfigure(panel_host.context());
                            surface_recovery.record_reconfigured();
                            needs_redraw = true;
                        } else {
                            needs_redraw = false;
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
                        state.shell.flush_frame_dones();
                        if panel_host.gpu_lost() {
                            trigger_gpu_lost = true;
                        }
                    }
                }
            }
        } else if !trigger_gpu_lost {
            state.shell.flush_frame_dones();
        }

        if trigger_gpu_lost || panel_host.gpu_lost() {
            recover_nested_gpu(
                &mut state,
                &mut panel_host,
                &mut scene,
                &mut surface_host,
                &window,
                &mut surface_recovery,
            )?;
            needs_redraw = true;
        } else {
            state.process_wgpu_captures(&mut scene, &mut panel_host, None, false);
            if panel_host.gpu_lost() {
                recover_nested_gpu(
                    &mut state,
                    &mut panel_host,
                    &mut scene,
                    &mut surface_host,
                    &window,
                    &mut surface_recovery,
                )?;
                needs_redraw = true;
            }
        }

        display
            .flush_clients()
            .context("Wayland client flush failed")?;

        let base_interval = if ipc_server.as_ref().is_some_and(IpcServer::has_active_io) {
            Duration::from_millis(4)
        } else {
            NESTED_FRAME_INTERVAL
        };
        let target_interval = match state.capture.next_recording_wait() {
            Some(rec_wait) => base_interval.min(rec_wait),
            None => base_interval,
        };
        if let Some(remaining) = target_interval.checked_sub(loop_start.elapsed()) {
            std::thread::sleep(remaining);
        }
    }

    info!(wayland_display = %socket_name, "kylver Stage B nested dev compositor exited");
    Ok(())
}

#[cfg(test)]
mod tests {
    use kylver_core::{Action, Rect, Size, WindowId};
    use kylver_ssd::{SsdHitZone, SsdMetrics, SsdWindowState, compute_titlebar_layout};
    use smithay::{
        backend::input::{Axis, AxisSource, ButtonState, KeyState, KeyboardKeyEvent},
        reexports::{
            wayland_server::Display,
            winit::{
                dpi::PhysicalPosition,
                event::{ElementState, MouseButton, MouseScrollDelta},
                keyboard::{KeyCode, NativeKeyCode, PhysicalKey},
            },
        },
    };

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
        let state = KylverState::new(
            display.handle(),
            "kylver-nested-unit-test".to_owned(),
            output_size,
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");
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
        let policy = SsdNegotiationPolicy::default();
        let mut adapter = NestedInputAdapter::new(1280, 720, false);

        // 1. Resize updates KylverState output size and reports new dimensions for wgpu::Surface.
        let resize_ev = adapter.translate_resize(1600, 900);
        let resize_out = apply_nested_event(resize_ev, &mut state, &mut hover, policy);
        assert_eq!(resize_out.resized, Some((1600, 900)));
        assert!(resize_out.needs_redraw);
        assert_eq!(state.core.output_size(), Size::new(1600, 900));

        // Zero-sized resize clamps cleanly to 1x1 without panicking.
        let zero_out = apply_nested_event(
            adapter.translate_resize(0, 0),
            &mut state,
            &mut hover,
            policy,
        );
        assert_eq!(zero_out.resized, Some((1, 1)));
        assert_eq!(state.core.output_size(), Size::new(1, 1));
        let _ = apply_nested_event(
            adapter.translate_resize(1280, 720),
            &mut state,
            &mut hover,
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
            let out = apply_nested_event(ev, &mut state, &mut hover, policy);
            assert!(out.needs_redraw);
        }
        let next_focus = state.core.focused_window().expect("focused window");
        assert_ne!(
            next_focus, initial_focus,
            "Mod+Tab must cycle focus to the other managed window"
        );

        // 3. CloseRequested sets `state.should_quit = true`.
        assert!(!state.should_quit);
        let _ = apply_nested_event(NestedEvent::CloseRequested, &mut state, &mut hover, policy);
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
        let policy = SsdNegotiationPolicy::default();
        let adapter = NestedInputAdapter::new(1280, 720, false);

        // Moving pointer over titlebar updates `ssd_hover` and returns Grab cursor icon.
        let move_ev =
            adapter.translate_cursor_moved(PhysicalPosition::new(drag_x, drag_y), 100_000);
        let move_out = apply_nested_event(move_ev, &mut state, &mut hover, policy);
        assert_eq!(
            hover.hovered(),
            (Some(win_id), Some(SsdHitZone::TitlebarDrag))
        );
        assert_eq!(move_out.ssd_cursor_icon, Some(SsdCursorIcon::Grab));
        assert_eq!(map_ssd_cursor_icon(SsdCursorIcon::Grab), CursorIcon::Grab);

        // Left-clicking the titlebar starts an interactive move grab without requiring Mod.
        let press_ev =
            adapter.translate_mouse_button(MouseButton::Left, ElementState::Pressed, 110_000);
        let _ = apply_nested_event(press_ev, &mut state, &mut hover, policy);
        assert!(
            state.core.active_grab().is_some(),
            "titlebar left click must start an interactive move grab"
        );
        assert_eq!(hover.hovered(), (None, None));

        // Releasing left mouse button ends the grab cleanly via `KylverState::handle_input_event`.
        let release_ev =
            adapter.translate_mouse_button(MouseButton::Left, ElementState::Released, 120_000);
        let _ = apply_nested_event(release_ev, &mut state, &mut hover, policy);
        assert!(state.core.active_grab().is_none());

        // Holding Mod (`Alt`) while left-clicking the SSD float button must bypass SSD action
        // routing so `Mod+LeftDrag` starts a window move grab instead of toggling floating state.
        let float_btn = layout.float_button.expect("float button must fit");
        let float_x = f64::from(rect.x + float_btn.x + float_btn.width * 0.5);
        let float_y = f64::from(rect.y + float_btn.y + float_btn.height * 0.5);
        let _ = apply_nested_event(
            adapter.translate_cursor_moved(PhysicalPosition::new(float_x, float_y), 130_000),
            &mut state,
            &mut hover,
            policy,
        );
        assert_eq!(
            hover.hovered(),
            (Some(win_id), Some(SsdHitZone::ButtonFloat))
        );
        state.modifiers.alt = true;
        let _ = apply_nested_event(
            adapter.translate_mouse_button(MouseButton::Left, ElementState::Pressed, 140_000),
            &mut state,
            &mut hover,
            policy,
        );
        assert!(
            state.core.active_grab().is_some(),
            "Mod+LeftClick over an SSD button must start a compositor move grab"
        );
        assert!(
            state.core.window(win_id).expect("window").floating,
            "Mod+LeftClick over float button must not toggle floating state via SSD"
        );
        let _ = apply_nested_event(
            adapter.translate_mouse_button(MouseButton::Left, ElementState::Released, 150_000),
            &mut state,
            &mut hover,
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
}
