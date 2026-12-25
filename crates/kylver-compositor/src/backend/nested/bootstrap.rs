// SPDX-License-Identifier: MIT

//! Start the host window, GPU and session, with ordered cleanup on startup and loop failure.

use super::{
    NestedEvent, NestedInputAdapter, SsdButtonTracker,
    dpms::Standby,
    gpu::{Graphics, sync_vulkan_protocols},
    output::{apply_nested_scale_120, scale_factor_to_scale_120},
    session::{InitialOutput, Session},
};
use crate::{
    CompositorConfig, SdNotifyGuard,
    signals::ShutdownSignalWatcher,
    state::{BackendStartup, KylverState},
    write_ready_file,
};
use anyhow::Context;
use kylver_core::Size;
use smithay::reexports::wayland_server::{Client, Display, DisplayHandle, ListeningSocket};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tracing::info;
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    platform::pump_events::{EventLoopExtPumpEvents, PumpStatus},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{Window, WindowAttributes, WindowId as WinitWindowId},
};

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

struct HostWindow {
    window: Arc<Window>,
    event_loop: EventLoop<()>,
    is_x11: bool,
    physical_size: (u32, u32),
    initial_scale_120: u32,
    initial_size: Size,
}

impl HostWindow {
    fn open(config: &CompositorConfig, socket_name: &str) -> anyhow::Result<Self> {
        let window_attrs = WindowAttributes::default()
            .with_title(format!("kylver (nested dev — {socket_name})"))
            .with_inner_size(LogicalSize::new(
                f64::from(config.initial_size.width.max(320)),
                f64::from(config.initial_size.height.max(240)),
            ));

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
            .ok_or_else(|| {
                anyhow::anyhow!("winit event loop did not resume to create nested window")
            })?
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
        Ok(Self {
            window,
            event_loop,
            is_x11,
            physical_size: (initial_w, initial_h),
            initial_scale_120,
            initial_size,
        })
    }
}

fn create_state(
    config: &CompositorConfig,
    display_handle: DisplayHandle,
    socket_name: &str,
    host: &HostWindow,
) -> anyhow::Result<KylverState> {
    let backend = BackendStartup {
        display_handle,
        socket_name: socket_name.to_owned(),
        initial_size: host.initial_size,
        track_renderer_buffers: true,
    };
    let mut state = KylverState::from_backend(backend, config)?;
    state.nested_alt_mod = true;
    state.max_outcome_strength = Some(kylver_protocol::automation::OutcomeStrength::Composited);
    state.suppress_activation_env = !config.publish_activation_env;
    #[cfg(debug_assertions)]
    if crate::ipc::audio_demo_requested() {
        state.suppress_activation_env = true;
    }
    let _ = apply_nested_scale_120(&mut state, host.initial_scale_120);
    Ok(state)
}

// Field order preserves teardown: release clients and session services, then state,
// surface/scene/device, window and finally winit's event loop.
pub(super) struct NestedBackend {
    pub(super) power: Standby,
    pub(super) pending_events: Vec<NestedEvent>,
    pub(super) ssd_buttons: SsdButtonTracker,
    pub(super) input_adapter: NestedInputAdapter,
    pub(super) clients: Vec<Client>,
    pub(super) locked_frame_submitted: bool,
    pub(super) needs_redraw: bool,
    pub(super) last_inactive_frame_cb: Instant,
    sd_notify: SdNotifyGuard,
    pub(super) session: Session,
    pub(super) state: KylverState,
    pub(super) graphics: Graphics,
    pub(super) window: Arc<Window>,
    pub(super) event_loop: EventLoop<()>,
    pub(super) socket_name: String,
    pub(super) listener: ListeningSocket,
    pub(super) display: Display<KylverState>,
    pub(super) signal_watcher: ShutdownSignalWatcher,
}

impl NestedBackend {
    fn start(config: &CompositorConfig) -> anyhow::Result<Self> {
        let signal_watcher = ShutdownSignalWatcher::new()
            .context("failed to register POSIX shutdown signal watcher")?;

        let display: Display<KylverState> = crate::backend::create_wayland_display()?;
        let display_handle = display.handle();

        let (listener, socket_name, _) =
            crate::backend::headless::bind_socket(config.socket_name.as_deref())?;

        let host = HostWindow::open(config, &socket_name)?;
        let (initial_w, initial_h) = host.physical_size;
        let mut graphics = Graphics::new(&host.window, initial_w, initial_h)?;
        let mut state = create_state(config, display_handle, &socket_name, &host)?;
        let _ = graphics.scene.sync_cursor_generation(&state);
        let dmabuf_advertised = sync_vulkan_protocols(&mut state, graphics.panel_host.context());
        let mut session = Session::start(config, &socket_name, &mut state)?;
        if let Some(path) = config.ready_file.as_deref()
            && let Err(err) = write_ready_file(path, &socket_name)
        {
            session.stop_xwayland(&mut state);
            session.close_sockets(listener);
            drop(signal_watcher);
            return Err(err);
        }
        let sd_notify = SdNotifyGuard::notify_ready(&format!(
            "kylver nested compositor listening on {socket_name}"
        ));

        session.start_shell(&display, &socket_name, &mut state);
        session.log_startup(
            &graphics,
            &state,
            InitialOutput {
                size: host.initial_size,
                dmabuf_advertised,
            },
        );
        session.launch_apps(config, &state);
        let clients = Vec::new();
        let input_adapter = NestedInputAdapter::new(initial_w, initial_h, host.is_x11);
        let ssd_buttons = SsdButtonTracker::new();
        let pending_events = Vec::with_capacity(32);
        let power = Standby::new(&state);
        Ok(Self {
            power,
            pending_events,
            ssd_buttons,
            input_adapter,
            clients,
            locked_frame_submitted: false,
            needs_redraw: true,
            last_inactive_frame_cb: Instant::now(),
            sd_notify,
            session,
            state,
            graphics,
            window: host.window,
            event_loop: host.event_loop,
            socket_name,
            listener,
            display,
            signal_watcher,
        })
    }

    fn shutdown(mut self) {
        self.session.stop_xwayland(&mut self.state);
        self.session.stop_supervisors();
        self.session.close_sockets(self.listener);
        // Emit STOPPING=1 only after the session environment and sockets are gone.
        drop(self.sd_notify);
        drop(self.signal_watcher);
        info!(target: super::LOG_TARGET, wayland_display = %self.socket_name, "kylver Stage B nested dev compositor exited");
    }
}

/// Runs the nested `winit` + `wgpu::Surface` Stage B development compositor on the current thread.
///
/// # Errors
/// Returns an error if the `winit` event loop/window, [`kylver_gpu::VulkanHostContext`], `wgpu::Surface`,
/// [`crate::backend::scene::StageBSceneHost`], Wayland display/socket, or `GPU_LOST` recovery fails.
pub fn run(config: CompositorConfig) -> anyhow::Result<()> {
    let mut backend = NestedBackend::start(&config)?;
    let result = backend.run_loop();
    backend.shutdown();
    result
}
