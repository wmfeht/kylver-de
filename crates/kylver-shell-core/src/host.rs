//! Multi-monitor GPU-free `calloop` event loop host for `kylver-shell`.
//!
//! [`ShellHost`] mounts per-output status bars (via a bar factory) and global overlay panels
//! (such as the Start Menu launcher), routes `kylver_shell_v1` events, `wl_seat` input,
//! [`ServiceHub`] reactive snapshots, and [`ShellAction`]s on a single `calloop` loop, and
//! signals readiness/shutdown via `sd_notify`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use calloop::EventLoop;
use calloop::channel::{self, Channel, Event as ChannelEvent, Sender};
use calloop_wayland_source::WaylandSource;
use kylver_protocol::ipc::{PanelSummary, sd_notify_ready, sd_notify_stopping};
use kylver_services::launcher::actions::{
    detect_terminal_command, open_recent_file, reap_exited_children,
};
use kylver_services::{ServiceHub, ServiceSlice, ShellSnapshot, SliceRevisions};
use rune::KeyEvent;
use thiserror::Error;
use wayland_client::Connection;
use wayland_client::backend::ObjectId;

use crate::cutout::DisplayCutouts;
use crate::overlay_host::{BarAnchorRegistry, LogicalRect, PopupCoordinator, TooltipManager};
use crate::panel_runtime::PanelRuntimeError;
use crate::surface::{
    BarEdge, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, KeyboardMode, OutputChangeEvent,
    OutputInfo, PanelDriver, PanelRole, ShellAction, ShellDispatcher, SurfaceContext,
    SurfacePlacement,
};
use crate::wayland::{
    KeyRepeatInfo, WaylandClientError, WaylandEvent, WaylandPanelHandle, WaylandShellClient,
    WaylandShellState,
};

/// Canonical `panel_id` used for the built-in launcher panel (`StartMenu`).
pub const DEFAULT_LAUNCHER_PANEL_ID: &str = "launcher";

/// Factory producing a per-output status bar [`PanelDriver`] whenever a `wl_output` connects.
pub type BarDriverFactory =
    Box<dyn Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError>>;

/// Errors returned by [`ShellHost::run`] and [`ShellHost::run_with_connection`].
#[derive(Debug, Error)]
pub enum ShellHostError {
    /// Connecting to or communicating with the Wayland compositor failed.
    #[error("Wayland client error: {0}")]
    Wayland(#[from] WaylandClientError),
    /// Creating or stepping a panel's CPU-only Rune runtime or `memfd` ring failed.
    #[error("panel runtime error: {0}")]
    PanelRuntime(#[from] PanelRuntimeError),
    /// Initializing or dispatching the `calloop` event loop failed.
    #[error("event loop error: {0}")]
    EventLoop(#[from] calloop::Error),
}

struct MountedPanel {
    panel_id: String,
    output_global_name: Option<u32>,
    output: Option<OutputInfo>,
    logical_size: (f32, f32),
    scale: f32,
    last_geometry: Option<(i32, i32, u32, u32)>,
    last_exclusive_zone: Option<(BarEdge, u32)>,
    last_keyboard_mode: Option<KeyboardMode>,
    last_visible: Option<bool>,
    last_frame_time: Instant,
    in_flight: bool,
    wayland: WaylandPanelHandle,
    driver: Box<dyn PanelDriver>,
}

struct HeldRepeatKey {
    surface_id: ObjectId,
    raw_keycode: u32,
    event: KeyEvent,
    next_fire: Instant,
}

/// Out-of-process GPU-free Kylver shell daemon host.
pub struct ShellHost {
    hub: ServiceHub,
    bar_factory: Option<BarDriverFactory>,
    global_panels: Vec<Box<dyn PanelDriver>>,
    cutouts: DisplayCutouts,
    bar_anchors: Arc<BarAnchorRegistry>,
    launcher_panel_id: String,
    action_tx: Sender<ShellAction>,
    action_rx: Option<Channel<ShellAction>>,
}

impl ShellHost {
    /// Creates a new [`ShellHost`] wired to `hub`.
    #[must_use]
    pub fn new(hub: ServiceHub) -> Self {
        let (action_tx, action_rx) = channel::channel();
        Self {
            hub,
            bar_factory: None,
            global_panels: Vec::new(),
            cutouts: DisplayCutouts::load_default(),
            bar_anchors: Arc::new(BarAnchorRegistry::new()),
            launcher_panel_id: DEFAULT_LAUNCHER_PANEL_ID.to_owned(),
            action_tx,
            action_rx: Some(action_rx),
        }
    }

    /// Returns a cloneable, thread-safe [`ShellDispatcher`] targeting this host's `calloop` loop.
    #[must_use]
    pub fn dispatcher(&self) -> ShellDispatcher {
        ShellDispatcher::from_calloop(self.action_tx.clone())
    }

    /// Returns the shared [`ServiceHub`] handle.
    #[must_use]
    pub fn service_hub(&self) -> &ServiceHub {
        &self.hub
    }

    /// Returns the shared [`BarAnchorRegistry`] for widget layout anchor capture.
    #[must_use]
    pub fn bar_anchors(&self) -> Arc<BarAnchorRegistry> {
        Arc::clone(&self.bar_anchors)
    }

    /// Configures the per-output bar factory invoked for every connected (and hotplugged) Wayland
    /// output.
    #[must_use]
    pub fn with_bar_factory(
        mut self,
        factory: impl Fn(
            &OutputInfo,
            ShellDispatcher,
        ) -> Result<Box<dyn PanelDriver>, PanelRuntimeError>
        + 'static,
    ) -> Self {
        self.bar_factory = Some(Box::new(factory));
        self
    }

    /// Registers a global overlay panel (such as `StartMenu`) mounted once across the session.
    #[must_use]
    pub fn with_panel(mut self, panel: Box<dyn PanelDriver>) -> Self {
        self.global_panels.push(panel);
        self
    }

    /// Registers a global overlay panel mutably before [`Self::run`].
    pub fn register_panel(&mut self, panel: Box<dyn PanelDriver>) {
        self.global_panels.push(panel);
    }

    /// Overrides the hardware [`DisplayCutouts`] table (useful in tests).
    #[must_use]
    pub fn with_cutouts(mut self, cutouts: DisplayCutouts) -> Self {
        self.cutouts = cutouts;
        self
    }

    /// Overrides the panel ID targeted by `launcher_command` and launcher [`ShellAction`]s
    /// (defaults to [`DEFAULT_LAUNCHER_PANEL_ID`]).
    #[must_use]
    pub fn with_launcher_panel_id(mut self, panel_id: impl Into<String>) -> Self {
        self.launcher_panel_id = panel_id.into();
        self
    }

    /// Connects to the compositor via `WAYLAND_SOCKET` or `WAYLAND_DISPLAY` and runs the shell
    /// `calloop` event loop until [`ShellAction::Quit`] or compositor disconnect.
    ///
    /// # Errors
    /// Returns [`ShellHostError`] if connecting, binding `kylver_shell_manager_v1`, or running
    /// the event loop fails.
    pub fn run(self) -> Result<(), ShellHostError> {
        let client = WaylandShellClient::connect_to_env()?;
        self.run_with_client(client)
    }

    /// Runs the shell event loop on an already-connected Wayland [`Connection`] (ideal for
    /// socketpair integration tests).
    ///
    /// # Errors
    /// Returns [`ShellHostError`] if initial protocol setup or loop dispatch fails.
    pub fn run_with_connection(self, connection: Connection) -> Result<(), ShellHostError> {
        let client = WaylandShellClient::from_connection(connection)?;
        self.run_with_client(client)
    }

    fn run_with_client(mut self, client: WaylandShellClient) -> Result<(), ShellHostError> {
        let (connection, event_queue, wayland_state) = client.into_parts();
        let mut event_loop: EventLoop<HostRuntime> = EventLoop::try_new()?;
        let loop_handle = event_loop.handle();

        let action_rx = self
            .action_rx
            .take()
            .unwrap_or_else(|| channel::channel().1);
        let dispatcher = self.dispatcher();

        let (snapshot_tx, snapshot_rx) = channel::channel::<Arc<ShellSnapshot>>();
        self.hub.subscribe(move |snap| {
            let _ = snapshot_tx.send(Arc::new(snap.clone()));
        });
        self.hub.start_background_watchers();

        let initial_snapshot = Arc::new(self.hub.snapshot());
        let initial_slices = initial_snapshot.slices;
        let initial_outputs = wayland_state.outputs();

        let mut runtime = HostRuntime {
            hub: self.hub.clone(),
            wayland: wayland_state,
            dispatcher,
            bar_factory: self.bar_factory.take(),
            cutouts: self.cutouts,
            bar_anchors: self.bar_anchors,
            popups: PopupCoordinator::new(),
            tooltips: TooltipManager::new(),
            launcher_panel_id: self.launcher_panel_id,
            outputs: initial_outputs.clone(),
            panels: BTreeMap::new(),
            latest_snapshot: initial_snapshot,
            last_slices: initial_slices,
            bar_hidden: false,
            held_repeat: None,
            should_quit: false,
        };

        // Mount registered global panels (e.g. StartMenu) and per-output status bars.
        for driver in self.global_panels.drain(..) {
            runtime.mount_panel(driver, None)?;
        }
        for output in initial_outputs.values() {
            runtime.mount_bar_for_output(output);
        }

        // Process any events captured during the initial roundtrip (e.g. initial state_snapshot or
        // theme_changed) before entering the steady-state loop.
        runtime.process_wayland_events();
        runtime.commit_pending_frames();
        let _ = connection.flush();

        let wayland_source = WaylandSource::new(connection.clone(), event_queue);
        loop_handle
            .insert_source(wayland_source, |_, queue, rt: &mut HostRuntime| {
                let count = queue.dispatch_pending(&mut rt.wayland)?;
                rt.process_wayland_events();
                Ok(count)
            })
            .map_err(|err| err.error)?;

        loop_handle
            .insert_source(action_rx, |event, _, rt: &mut HostRuntime| match event {
                ChannelEvent::Msg(action) => rt.handle_action(action),
                ChannelEvent::Closed => rt.should_quit = true,
            })
            .map_err(|err| err.error)?;

        loop_handle
            .insert_source(snapshot_rx, |event, _, rt: &mut HostRuntime| {
                if let ChannelEvent::Msg(snapshot) = event {
                    rt.apply_service_snapshot(snapshot);
                }
            })
            .map_err(|err| err.error)?;

        sd_notify_ready("kylver-shell running");

        let mut loop_result = Ok(());
        while !runtime.should_quit {
            let timeout = runtime.next_timeout(Instant::now());
            if let Err(err) = event_loop.dispatch(timeout, &mut runtime) {
                tracing::info!(error = %err, "Wayland/calloop dispatch ended; shutting down shell");
                loop_result = Err(ShellHostError::EventLoop(err));
                break;
            }

            let now = Instant::now();
            runtime.tick_timers(now);
            runtime.process_wayland_events();
            runtime.commit_pending_frames();
            let _ = reap_exited_children();
            reap_host_children();

            if let Err(err) = connection.flush() {
                tracing::info!(error = %err, "Wayland connection closed; shutting down shell");
                break;
            }
        }

        sd_notify_stopping();
        runtime.shutdown();
        let _ = connection.flush();

        if runtime.should_quit {
            Ok(())
        } else {
            loop_result
        }
    }
}

struct HostRuntime {
    hub: ServiceHub,
    wayland: WaylandShellState,
    dispatcher: ShellDispatcher,
    bar_factory: Option<BarDriverFactory>,
    cutouts: DisplayCutouts,
    bar_anchors: Arc<BarAnchorRegistry>,
    popups: PopupCoordinator,
    tooltips: TooltipManager,
    launcher_panel_id: String,
    outputs: BTreeMap<u32, OutputInfo>,
    panels: BTreeMap<String, MountedPanel>,
    latest_snapshot: Arc<ShellSnapshot>,
    last_slices: SliceRevisions,
    bar_hidden: bool,
    held_repeat: Option<HeldRepeatKey>,
    should_quit: bool,
}

impl HostRuntime {
    fn mount_bar_for_output(&mut self, output: &OutputInfo) {
        let Some(factory) = &self.bar_factory else {
            return;
        };
        let panel_id = format!("bar:{}", output.connector_name);
        if self.panels.contains_key(&panel_id) {
            return;
        }
        match factory(output, self.dispatcher.clone()) {
            Ok(driver) => {
                if let Err(err) = self.mount_panel(driver, Some(output.clone())) {
                    tracing::warn!(
                        panel_id = %panel_id,
                        error = %err,
                        "failed to mount status bar for output"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(
                    output = %output.connector_name,
                    error = %err,
                    "bar factory failed to create panel driver"
                );
            }
        }
    }

    fn mount_panel(
        &mut self,
        mut driver: Box<dyn PanelDriver>,
        output: Option<OutputInfo>,
    ) -> Result<(), ShellHostError> {
        let spec = driver.spec().clone();
        let panel_id = spec.panel_id.clone();
        let output_gid = output.as_ref().map(|o| o.global_name);

        let wayland_panel =
            self.wayland
                .create_panel(panel_id.clone(), output_gid, spec.role, spec.layer)?;

        // Attach the initial double-buffered memfd ring before configuring geometry or visibility.
        let _ = driver.take_ring_reattach();
        wayland_panel.attach_ring(driver.ring_fd(), driver.ring_byte_size());

        let output_size = output.as_ref().map_or(
            (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            OutputInfo::logical_size,
        );
        let scale = output.as_ref().map_or(1.0, |o| o.scale);

        let floating = self.latest_snapshot.config.bar.floating;
        let rect = self.compute_panel_rect(&*driver, output.as_ref(), output_size, floating);
        driver.set_viewport((rect.width, rect.height), scale);

        let initial_visible = if spec.role == PanelRole::Bar && self.bar_hidden {
            false
        } else {
            driver.is_visible()
        };
        driver.set_visible(initial_visible);

        let ctx = self.build_context(
            &panel_id,
            output.clone(),
            (rect.width, rect.height),
            scale,
            initial_visible,
        );
        driver.on_context(&ctx);

        let mut mounted = MountedPanel {
            panel_id: panel_id.clone(),
            output_global_name: output_gid,
            output,
            logical_size: (rect.width, rect.height),
            scale,
            last_geometry: None,
            last_exclusive_zone: None,
            last_keyboard_mode: None,
            last_visible: None,
            last_frame_time: Instant::now(),
            in_flight: false,
            wayland: wayland_panel,
            driver,
        };
        self.sync_panel_properties(&mut mounted, rect);
        self.panels.insert(panel_id, mounted);
        Ok(())
    }

    fn compute_panel_rect(
        &self,
        driver: &dyn PanelDriver,
        output: Option<&OutputInfo>,
        output_size: (f32, f32),
        floating: bool,
    ) -> LogicalRect {
        let mut rect = driver.desired_geometry(output_size, floating);
        if let SurfacePlacement::Bar { edge, .. } = driver.spec().placement
            && let Some(connector) = output.map(|o| o.connector_name.as_str())
        {
            if edge.is_horizontal() {
                rect.height = self
                    .cutouts
                    .effective_bar_size(connector, edge, rect.height);
                if edge == BarEdge::Bottom {
                    rect.y = (output_size.1 - rect.height).max(0.0);
                }
            } else {
                rect.width = self.cutouts.effective_bar_size(connector, edge, rect.width);
                if edge == BarEdge::Right {
                    rect.x = (output_size.0 - rect.width).max(0.0);
                }
            }
        }
        rect
    }

    fn sync_panel_properties(&self, panel: &mut MountedPanel, rect: LogicalRect) {
        let geom = rect.to_protocol_geometry();
        if panel.last_geometry != Some(geom) {
            panel.wayland.set_geometry(geom.0, geom.1, geom.2, geom.3);
            panel.last_geometry = Some(geom);
        }

        let floating = self.latest_snapshot.config.bar.floating;
        let mut zone = panel.driver.desired_exclusive_zone(floating);
        if let Some((edge, size)) = zone
            && let Some(connector) = panel.output.as_ref().map(|o| o.connector_name.as_str())
        {
            let raised = self
                .cutouts
                .effective_bar_size(connector, edge, size as f32)
                .ceil() as u32;
            zone = Some((edge, raised));
        }
        if panel.last_exclusive_zone != zone {
            panel.wayland.set_exclusive_zone(zone);
            panel.last_exclusive_zone = zone;
        }

        let visible = panel.driver.is_visible();
        let kb_mode = if visible {
            panel.driver.keyboard_mode()
        } else {
            KeyboardMode::None
        };
        if panel.last_keyboard_mode != Some(kb_mode) {
            panel.wayland.set_keyboard_interactivity(kb_mode);
            panel.last_keyboard_mode = Some(kb_mode);
        }

        if panel.last_visible != Some(visible) {
            panel.wayland.set_visible(visible);
            panel.last_visible = Some(visible);
        }
    }

    fn build_context(
        &self,
        panel_id: &str,
        output: Option<OutputInfo>,
        logical_size: (f32, f32),
        scale: f32,
        visible: bool,
    ) -> SurfaceContext {
        let mut ctx = SurfaceContext::new(
            panel_id.to_owned(),
            Arc::clone(&self.latest_snapshot),
            output,
            logical_size,
            scale,
            visible,
        );
        ctx.active_popout_owner = self.effective_active_popout_owner();
        ctx
    }

    fn effective_active_popout_owner(&self) -> Option<String> {
        self.popups
            .active_popout_owner()
            .map(str::to_owned)
            .or_else(|| {
                self.panels
                    .get(&self.launcher_panel_id)
                    .filter(|p| p.driver.is_visible())
                    .map(|_| self.launcher_panel_id.clone())
            })
    }

    fn apply_service_snapshot(&mut self, snapshot: Arc<ShellSnapshot>) {
        let prev_slices = self.last_slices;
        let config_changed = snapshot
            .slices
            .any_changed(&prev_slices, &[ServiceSlice::Config]);
        self.last_slices = snapshot.slices;
        self.latest_snapshot = Arc::clone(&snapshot);

        let panel_ids: Vec<String> = self.panels.keys().cloned().collect();
        let floating = self.latest_snapshot.config.bar.floating;
        let popout_owner = self.effective_active_popout_owner();

        for id in panel_ids {
            let Some(panel) = self.panels.get(&id) else {
                continue;
            };
            let interested = snapshot
                .slices
                .any_changed(&prev_slices, panel.driver.interested_slices());
            if !interested && !config_changed {
                continue;
            }
            let output_size = panel.output.as_ref().map_or(
                (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
                OutputInfo::logical_size,
            );
            let rect = self.compute_panel_rect(
                &*panel.driver,
                panel.output.as_ref(),
                output_size,
                floating,
            );
            let ctx = SurfaceContext {
                panel_id: id.clone(),
                snapshot: Arc::clone(&self.latest_snapshot),
                output: panel.output.clone(),
                logical_size: (rect.width, rect.height),
                scale: panel.scale,
                visible: panel.driver.is_visible(),
                active_popout_owner: popout_owner.clone(),
            };
            if let Some(panel) = self.panels.get_mut(&id) {
                if config_changed {
                    panel.logical_size = (rect.width, rect.height);
                    panel.driver.set_viewport(panel.logical_size, panel.scale);
                }
                if interested {
                    panel.driver.on_context(&ctx);
                }
            }
            if config_changed && let Some(mut panel) = self.panels.remove(&id) {
                self.sync_panel_properties(&mut panel, rect);
                self.panels.insert(id, panel);
            }
        }
    }

    fn process_wayland_events(&mut self) {
        let events = self.wayland.drain_events();
        for event in events {
            match event {
                WaylandEvent::OutputChanged(change) => self.handle_output_change(change),
                WaylandEvent::StateSnapshot(snapshot) => {
                    self.hub.update_compositor_snapshot(snapshot);
                }
                WaylandEvent::ThemeChanged(toml_payload) => {
                    if let Err(err) = self.hub.apply_theme_toml(&toml_payload) {
                        tracing::warn!(error = %err, "failed to apply theme_changed payload");
                    }
                }
                WaylandEvent::LauncherCommand { action, route } => {
                    self.handle_launcher_command(&action, route.as_deref());
                }
                WaylandEvent::BarCommand { action } => {
                    self.handle_bar_command(&action);
                }
                WaylandEvent::ShellCommand {
                    seq,
                    target,
                    action,
                    args_json,
                } => {
                    self.handle_shell_command(seq, &target, &action, &args_json);
                }
                WaylandEvent::GpuReset => {
                    tracing::info!("received compositor gpu_reset; resyncing all panel atlases");
                    for panel in self.panels.values_mut() {
                        panel.in_flight = false;
                        panel.driver.on_gpu_reset();
                    }
                }
                WaylandEvent::PanelConfigure {
                    panel_id,
                    width,
                    height,
                    scale_120,
                    output_name,
                } => {
                    self.handle_panel_configure(&panel_id, width, height, scale_120, &output_name);
                }
                WaylandEvent::PanelFrameDone {
                    panel_id,
                    slot_idx,
                    frame_seq,
                } => {
                    if let Some(panel) = self.panels.get_mut(&panel_id) {
                        panel.in_flight = false;
                        panel.driver.on_frame_done(slot_idx, frame_seq);
                    }
                }
                WaylandEvent::PanelClosed { panel_id } => {
                    if let Some(panel) = self.panels.remove(&panel_id) {
                        let surface_id = panel.wayland.surface_id();
                        self.wayland.unregister_surface(&surface_id);
                        panel.wayland.destroy();
                    }
                }
                WaylandEvent::PointerMove { surface_id, x, y } => {
                    if let Some(panel_id) = self
                        .wayland
                        .panel_id_for_surface(&surface_id)
                        .map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                    {
                        panel.driver.on_pointer_move(x, y);
                    }
                }
                WaylandEvent::PointerLeave { surface_id } => {
                    if let Some(panel_id) = self
                        .wayland
                        .panel_id_for_surface(&surface_id)
                        .map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                    {
                        panel.driver.on_pointer_leave();
                    }
                }
                WaylandEvent::PointerButton {
                    surface_id,
                    x,
                    y,
                    button,
                    pressed,
                } => {
                    if let Some(panel_id) = self
                        .wayland
                        .panel_id_for_surface(&surface_id)
                        .map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                    {
                        panel.driver.on_pointer_button(x, y, button, pressed);
                    }
                }
                WaylandEvent::PointerScroll {
                    surface_id,
                    x,
                    y,
                    dx,
                    dy,
                } => {
                    if let Some(panel_id) = self
                        .wayland
                        .panel_id_for_surface(&surface_id)
                        .map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                    {
                        panel.driver.on_pointer_scroll(x, y, dx, dy);
                    }
                }
                WaylandEvent::KeyboardEnter { surface_id } => {
                    if let Some(panel_id) = self
                        .wayland
                        .panel_id_for_surface(&surface_id)
                        .map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                    {
                        panel.driver.on_keyboard_enter();
                    }
                }
                WaylandEvent::KeyboardLeave { surface_id } => {
                    self.held_repeat = None;
                    if let Some(panel_id) = self
                        .wayland
                        .panel_id_for_surface(&surface_id)
                        .map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                    {
                        panel.driver.on_keyboard_leave();
                    }
                }
                WaylandEvent::KeyboardKey {
                    surface_id,
                    raw_keycode,
                    event,
                    pressed,
                    repeats,
                } => {
                    if pressed {
                        let repeat_info = self.wayland.repeat_info();
                        if repeats && repeat_info.rate_hz > 0 {
                            let delay = Duration::from_millis(repeat_info.delay_ms.max(1) as u64);
                            self.held_repeat = Some(HeldRepeatKey {
                                surface_id: surface_id.clone(),
                                raw_keycode,
                                event: event.clone(),
                                next_fire: Instant::now() + delay,
                            });
                        } else {
                            self.held_repeat = None;
                        }
                    } else if self
                        .held_repeat
                        .as_ref()
                        .is_some_and(|held| held.raw_keycode == raw_keycode)
                    {
                        self.held_repeat = None;
                    }

                    if let Some(panel_id) = self
                        .wayland
                        .panel_id_for_surface(&surface_id)
                        .map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                    {
                        let _ = panel.driver.on_key(event, pressed, false, &self.dispatcher);
                    }
                }
                WaylandEvent::KeyboardModifiers {
                    surface_id,
                    mods,
                    mod_state,
                } => {
                    if let Some(sid) = surface_id
                        && let Some(panel_id) =
                            self.wayland.panel_id_for_surface(&sid).map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                    {
                        panel.driver.on_modifiers(mods, mod_state);
                    }
                }
                WaylandEvent::KeyboardRepeatInfo(KeyRepeatInfo { rate_hz, .. }) => {
                    if rate_hz <= 0 {
                        self.held_repeat = None;
                    }
                }
            }
        }
    }

    fn handle_output_change(&mut self, change: OutputChangeEvent) {
        match change {
            OutputChangeEvent::Added(info) => {
                self.outputs.insert(info.global_name, info.clone());
                self.mount_bar_for_output(&info);
            }
            OutputChangeEvent::Updated(info) => {
                let gid = info.global_name;
                self.outputs.insert(gid, info.clone());
                let affected: Vec<String> = self
                    .panels
                    .iter()
                    .filter(|(_, p)| p.output_global_name == Some(gid))
                    .map(|(id, _)| id.clone())
                    .collect();
                let floating = self.latest_snapshot.config.bar.floating;
                for id in affected {
                    if let Some(mut panel) = self.panels.remove(&id) {
                        panel.output = Some(info.clone());
                        panel.scale = info.scale;
                        let rect = self.compute_panel_rect(
                            &*panel.driver,
                            panel.output.as_ref(),
                            info.logical_size(),
                            floating,
                        );
                        panel.logical_size = (rect.width, rect.height);
                        panel.driver.set_viewport(panel.logical_size, panel.scale);
                        let ctx = self.build_context(
                            &id,
                            panel.output.clone(),
                            panel.logical_size,
                            panel.scale,
                            panel.driver.is_visible(),
                        );
                        panel.driver.on_context(&ctx);
                        self.sync_panel_properties(&mut panel, rect);
                        self.panels.insert(id, panel);
                    }
                }
            }
            OutputChangeEvent::Removed {
                global_name,
                connector_name,
            } => {
                self.outputs.remove(&global_name);
                self.bar_anchors.clear_monitor(&connector_name);
                self.bar_anchors.clear_monitor_global_id(global_name);
                let _ = self.popups.dismiss_for_monitor(global_name);
                self.popups.clear_bar_targets_for_monitor(Some(global_name));

                let doomed: Vec<String> = self
                    .panels
                    .iter()
                    .filter(|(_, p)| p.output_global_name == Some(global_name))
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in doomed {
                    if let Some(panel) = self.panels.remove(&id) {
                        let sid = panel.wayland.surface_id();
                        self.wayland.unregister_surface(&sid);
                        panel.wayland.destroy();
                    }
                }
            }
        }
    }

    fn handle_panel_configure(
        &mut self,
        panel_id: &str,
        width: u32,
        height: u32,
        scale_120: u32,
        output_name: &str,
    ) {
        let Some(mut panel) = self.panels.remove(panel_id) else {
            return;
        };
        let scale = if scale_120 > 0 {
            (scale_120 as f32) / 120.0
        } else {
            panel.scale
        };
        let out_w = if width > 0 {
            width as f32
        } else {
            DEFAULT_OUTPUT_WIDTH
        };
        let out_h = if height > 0 {
            height as f32
        } else {
            DEFAULT_OUTPUT_HEIGHT
        };

        let existing_gid = panel.output_global_name.unwrap_or(0);
        let refresh_mhz = panel.output.as_ref().map_or(0, |o| o.refresh_mhz);
        let updated_output = OutputInfo::new(
            existing_gid,
            if output_name.is_empty() {
                panel
                    .output
                    .as_ref()
                    .map_or_else(String::new, |o| o.connector_name.clone())
            } else {
                output_name.to_owned()
            },
            out_w,
            out_h,
            scale,
            refresh_mhz,
        );
        panel.output = Some(updated_output);
        panel.scale = scale;

        let floating = self.latest_snapshot.config.bar.floating;
        let rect = self.compute_panel_rect(
            &*panel.driver,
            panel.output.as_ref(),
            (out_w, out_h),
            floating,
        );
        panel.logical_size = (rect.width, rect.height);
        panel.driver.set_viewport(panel.logical_size, panel.scale);
        let ctx = self.build_context(
            panel_id,
            panel.output.clone(),
            panel.logical_size,
            panel.scale,
            panel.driver.is_visible(),
        );
        panel.driver.on_context(&ctx);
        self.sync_panel_properties(&mut panel, rect);
        self.panels.insert(panel_id.to_owned(), panel);
    }

    fn handle_action(&mut self, action: ShellAction) {
        match action {
            ShellAction::SwitchWorkspace(id) => self.wayland.switch_workspace(id),
            ShellAction::CycleLayout => self.wayland.cycle_layout(),
            ShellAction::SetLayout(layout_id) => self.wayland.set_layout(&layout_id),
            ShellAction::FocusWindow(id) => self.wayland.focus_window(id),
            ShellAction::CloseWindow(id) => self.wayland.close_window(id),
            ShellAction::ToggleFloat(id) => self.wayland.toggle_float(id),
            ShellAction::ReloadTheme => {
                let _ = self.hub.reload_theme();
                self.wayland.reload_theme();
            }
            ShellAction::ShowPanel(id) => self.set_panel_visibility(&id, true),
            ShellAction::HidePanel(id) => self.set_panel_visibility(&id, false),
            ShellAction::TogglePanel(id) => {
                let currently_visible = self
                    .panels
                    .get(&id)
                    .is_some_and(|panel| panel.driver.is_visible());
                self.set_panel_visibility(&id, !currently_visible);
            }
            ShellAction::ToggleLauncher(route) => {
                self.handle_launcher_command("toggle", route.as_deref());
            }
            ShellAction::ShowLauncher(route) => {
                self.handle_launcher_command("show", route.as_deref());
            }
            ShellAction::HideLauncher => {
                self.handle_launcher_command("close", None);
            }
            ShellAction::SetPanelVisibility { id, visible } => {
                self.set_panel_visibility(&id, visible);
            }
            ShellAction::SetKeyboardMode { id, mode } => {
                if let Some(panel) = self.panels.get_mut(&id) {
                    panel.wayland.set_keyboard_interactivity(mode);
                    panel.last_keyboard_mode = Some(mode);
                }
            }
            ShellAction::LaunchApp {
                program,
                args,
                terminal,
            } => {
                self.hub.spawn_blocking(move || {
                    if let Err(err) = spawn_detached_app(&program, &args, terminal) {
                        tracing::warn!(program = %program, error = %err, "failed to launch app");
                    }
                });
            }
            ShellAction::OpenFile(path) => {
                self.hub.spawn_blocking(move || {
                    let path_buf = PathBuf::from(&path);
                    if let Err(err) = open_recent_file(&path_buf, None) {
                        tracing::warn!(path = %path, error = %err, "failed to open file");
                    }
                });
            }
            ShellAction::PinItem(id) => {
                if let Err(err) = self.hub.pin_item(&id) {
                    tracing::warn!(item_id = %id, error = %err, "failed to pin launcher item");
                }
            }
            ShellAction::UnpinItem(id) => {
                if let Err(err) = self.hub.unpin_item(&id) {
                    tracing::warn!(item_id = %id, error = %err, "failed to unpin launcher item");
                }
            }
            ShellAction::ApplyThemePreset(preset) => {
                if let Err(err) = self.hub.apply_theme_preset(&preset) {
                    tracing::warn!(preset = %preset, error = %err, "failed to apply theme preset");
                }
            }
            ShellAction::Quit => {
                self.should_quit = true;
            }
        }
    }

    fn set_panel_visibility(&mut self, panel_id: &str, visible: bool) {
        let Some(mut panel) = self.panels.remove(panel_id) else {
            return;
        };
        panel.driver.set_visible(visible);
        let output_size = panel.output.as_ref().map_or(
            (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            OutputInfo::logical_size,
        );
        let floating = self.latest_snapshot.config.bar.floating;
        let rect =
            self.compute_panel_rect(&*panel.driver, panel.output.as_ref(), output_size, floating);
        let ctx = self.build_context(
            panel_id,
            panel.output.clone(),
            panel.logical_size,
            panel.scale,
            visible,
        );
        panel.driver.on_context(&ctx);
        self.sync_panel_properties(&mut panel, rect);
        self.panels.insert(panel_id.to_owned(), panel);
        self.refresh_bar_popout_owners();
    }

    fn refresh_bar_popout_owners(&mut self) {
        let owner = self.effective_active_popout_owner();
        let bar_ids: Vec<String> = self
            .panels
            .iter()
            .filter(|(_, p)| p.driver.spec().role == PanelRole::Bar)
            .map(|(id, _)| id.clone())
            .collect();
        for id in bar_ids {
            if let Some(panel) = self.panels.get_mut(&id) {
                let mut ctx = SurfaceContext::new(
                    id.clone(),
                    Arc::clone(&self.latest_snapshot),
                    panel.output.clone(),
                    panel.logical_size,
                    panel.scale,
                    panel.driver.is_visible(),
                );
                ctx.active_popout_owner = owner.clone();
                panel.driver.on_context(&ctx);
            }
        }
    }

    fn handle_launcher_command(&mut self, action: &str, route: Option<&str>) {
        let id = self.launcher_panel_id.clone();
        match action {
            "toggle" => {
                let was_visible = self.panels.get(&id).is_some_and(|p| p.driver.is_visible());
                if was_visible {
                    self.set_panel_visibility(&id, false);
                    if let Some(panel) = self.panels.get_mut(&id) {
                        let _ = panel.driver.on_command("close", &[], &self.dispatcher);
                    }
                } else {
                    let args: Vec<String> = route.into_iter().map(str::to_owned).collect();
                    if let Some(panel) = self.panels.get_mut(&id) {
                        let _ = panel.driver.on_command("show", &args, &self.dispatcher);
                    }
                    self.set_panel_visibility(&id, true);
                }
            }
            "show" => {
                let args: Vec<String> = route.into_iter().map(str::to_owned).collect();
                if let Some(panel) = self.panels.get_mut(&id) {
                    let _ = panel.driver.on_command("show", &args, &self.dispatcher);
                }
                self.set_panel_visibility(&id, true);
            }
            "close" | "hide" => {
                self.set_panel_visibility(&id, false);
                if let Some(panel) = self.panels.get_mut(&id) {
                    let _ = panel.driver.on_command("close", &[], &self.dispatcher);
                }
            }
            "refresh" => {
                self.hub.refresh_launcher();
                if let Some(panel) = self.panels.get_mut(&id) {
                    let _ = panel.driver.on_command("refresh", &[], &self.dispatcher);
                }
            }
            "pin" => {
                if let Some(item_id) = route
                    && let Err(err) = self.hub.pin_item(item_id)
                {
                    tracing::warn!(item_id, error = %err, "failed to pin item from launcher_command");
                }
            }
            "unpin" => {
                if let Some(item_id) = route
                    && let Err(err) = self.hub.unpin_item(item_id)
                {
                    tracing::warn!(item_id, error = %err, "failed to unpin item from launcher_command");
                }
            }
            other => {
                let args: Vec<String> = route.into_iter().map(str::to_owned).collect();
                if let Some(panel) = self.panels.get_mut(&id) {
                    let _ = panel.driver.on_command(other, &args, &self.dispatcher);
                }
            }
        }
    }

    fn handle_bar_command(&mut self, action: &str) {
        let next_hidden = match action {
            "show" => false,
            "hide" => true,
            "toggle" => !self.bar_hidden,
            other => {
                tracing::warn!(action = other, "ignoring unknown bar_command action");
                return;
            }
        };
        self.bar_hidden = next_hidden;
        let bar_ids: Vec<String> = self
            .panels
            .iter()
            .filter(|(_, p)| p.driver.spec().role == PanelRole::Bar)
            .map(|(id, _)| id.clone())
            .collect();
        for id in bar_ids {
            self.set_panel_visibility(&id, !next_hidden);
        }
    }

    fn handle_shell_command(&mut self, seq: u32, target: &str, action: &str, args_json: &str) {
        let args = parse_command_args(args_json);
        let result: Result<serde_json::Value, String> = match target {
            "shell" => self.handle_builtin_shell_command(action, &args),
            "bar" => {
                self.handle_bar_command(action);
                Ok(serde_json::json!({ "bar_hidden": self.bar_hidden }))
            }
            t if t == self.launcher_panel_id => {
                self.handle_launcher_command(action, args.first().map(String::as_str));
                let visible = self
                    .panels
                    .get(&self.launcher_panel_id)
                    .is_some_and(|p| p.driver.is_visible());
                Ok(serde_json::json!({ "panel_id": self.launcher_panel_id, "visible": visible }))
            }
            panel_id => match self.panels.get_mut(panel_id) {
                Some(panel) => panel.driver.on_command(action, &args, &self.dispatcher),
                None => Err(format!("unknown shell panel `{panel_id}`")),
            },
        };

        match result {
            Ok(val) => {
                let payload = serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_owned());
                self.wayland.shell_reply(seq, true, &payload);
            }
            Err(err_msg) => {
                let payload = serde_json::json!({ "error": err_msg }).to_string();
                self.wayland.shell_reply(seq, false, &payload);
            }
        }
    }

    fn handle_builtin_shell_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "list" => {
                let summaries: Vec<PanelSummary> = self
                    .panels
                    .values()
                    .map(|panel| {
                        let spec = panel.driver.spec();
                        PanelSummary {
                            panel_id: panel.panel_id.clone(),
                            role: spec.role.as_str().to_owned(),
                            layer: spec.layer.as_str().to_owned(),
                            output_name: panel.output.as_ref().map(|o| o.connector_name.clone()),
                            visible: panel.driver.is_visible(),
                            width: panel.logical_size.0.round().max(0.0) as u32,
                            height: panel.logical_size.1.round().max(0.0) as u32,
                        }
                    })
                    .collect();
                serde_json::to_value(summaries).map_err(|err| err.to_string())
            }
            "show" => {
                let id = args
                    .first()
                    .ok_or_else(|| "missing panel_id argument for `show`".to_owned())?;
                if !self.panels.contains_key(id) {
                    return Err(format!("unknown shell panel `{id}`"));
                }
                self.set_panel_visibility(id, true);
                Ok(serde_json::json!({ "panel_id": id, "visible": true }))
            }
            "hide" => {
                let id = args
                    .first()
                    .ok_or_else(|| "missing panel_id argument for `hide`".to_owned())?;
                if !self.panels.contains_key(id) {
                    return Err(format!("unknown shell panel `{id}`"));
                }
                self.set_panel_visibility(id, false);
                Ok(serde_json::json!({ "panel_id": id, "visible": false }))
            }
            "toggle" => {
                let id = args
                    .first()
                    .ok_or_else(|| "missing panel_id argument for `toggle`".to_owned())?;
                let current = self
                    .panels
                    .get(id)
                    .ok_or_else(|| format!("unknown shell panel `{id}`"))?
                    .driver
                    .is_visible();
                self.set_panel_visibility(id, !current);
                Ok(serde_json::json!({ "panel_id": id, "visible": !current }))
            }
            "reload" => {
                let _ = self.hub.reload_config();
                let _ = self.hub.reload_theme();
                self.hub.refresh_launcher();
                Ok(serde_json::json!({ "reloaded": true }))
            }
            other => Err(format!("unknown shell command `{other}`")),
        }
    }

    fn next_timeout(&self, now: Instant) -> Option<Duration> {
        let mut earliest: Option<Instant> = None;
        if let Some(held) = &self.held_repeat {
            earliest = Some(held.next_fire);
        }
        if let Some(tt_deadline) = self.tooltips.next_deadline() {
            earliest = Some(earliest.map_or(tt_deadline, |prev| prev.min(tt_deadline)));
        }
        earliest.map(|deadline| deadline.saturating_duration_since(now))
    }

    fn tick_timers(&mut self, now: Instant) {
        if let Some(held) = &mut self.held_repeat
            && now >= held.next_fire
        {
            let repeat_info = self.wayland.repeat_info();
            if repeat_info.rate_hz > 0 {
                let interval = Duration::from_secs_f64(1.0 / (repeat_info.rate_hz as f64));
                held.next_fire = now + interval;
                let surface_id = held.surface_id.clone();
                let ev = held.event.clone();
                if let Some(panel_id) = self
                    .wayland
                    .panel_id_for_surface(&surface_id)
                    .map(str::to_owned)
                    && let Some(panel) = self.panels.get_mut(&panel_id)
                {
                    let _ = panel.driver.on_key(ev, true, true, &self.dispatcher);
                }
            } else {
                self.held_repeat = None;
            }
        }

        if let Some(tt_deadline) = self.tooltips.next_deadline()
            && now >= tt_deadline
        {
            let _ = self.tooltips.tick(now);
        }
    }

    fn commit_pending_frames(&mut self) {
        let now = Instant::now();
        for panel in self.panels.values_mut() {
            if !panel.driver.is_visible() || panel.in_flight || !panel.driver.needs_frame() {
                continue;
            }
            let dt = now
                .saturating_duration_since(panel.last_frame_time)
                .as_secs_f64()
                .clamp(0.0, 0.05);
            panel.last_frame_time = now;

            match panel.driver.step_frame(dt, &self.dispatcher) {
                Ok(Some(meta)) => {
                    if panel.driver.take_ring_reattach() {
                        panel
                            .wayland
                            .attach_ring(panel.driver.ring_fd(), panel.driver.ring_byte_size());
                    }
                    panel.wayland.commit_frame(&meta);
                    panel.in_flight = true;
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        panel_id = %panel.panel_id,
                        error = %err,
                        "failed to step panel frame"
                    );
                }
            }
        }
    }

    fn shutdown(&mut self) {
        self.hub.stop();
        let panels: Vec<MountedPanel> = std::mem::take(&mut self.panels).into_values().collect();
        for panel in panels {
            let sid = panel.wayland.surface_id();
            self.wayland.unregister_surface(&sid);
            panel.wayland.destroy();
        }
    }
}

fn parse_command_args(args_json: &str) -> Vec<String> {
    let trimmed = args_json.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(serde_json::Value::Array(items)) => items
            .into_iter()
            .map(|v| match v {
                serde_json::Value::String(s) => s,
                other => other.to_string(),
            })
            .collect(),
        Ok(serde_json::Value::String(s)) => vec![s],
        Ok(serde_json::Value::Null) => Vec::new(),
        Ok(other) => vec![other.to_string()],
        Err(_) => vec![trimmed.to_owned()],
    }
}

static HOST_SPAWNED_CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());

fn reap_host_children() {
    let mut guard = HOST_SPAWNED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
}

fn spawn_detached_app(program: &str, args: &[String], terminal: bool) -> Result<(), String> {
    if program.trim().is_empty() {
        return Err("empty program name".to_owned());
    }
    let mut cmd = if terminal {
        let (term_bin, term_args) = detect_terminal_command()
            .ok_or_else(|| "no terminal emulator found in $TERMINAL or $PATH".to_owned())?;
        let mut c = Command::new(term_bin);
        c.args(term_args).arg(program).args(args);
        c
    } else {
        let mut c = Command::new(program);
        c.args(args);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd
        .spawn()
        .map_err(|err| format!("failed to spawn `{program}`: {err}"))?;
    let mut guard = HOST_SPAWNED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain_mut(|existing| matches!(existing.try_wait(), Ok(None)));
    guard.push(child);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shell_command_args_variants() {
        assert!(parse_command_args("").is_empty());
        assert!(parse_command_args("null").is_empty());
        assert_eq!(parse_command_args(r#"["a", "b"]"#), vec!["a", "b"]);
        assert_eq!(parse_command_args(r#""apps""#), vec!["apps"]);
        assert_eq!(parse_command_args("raw-arg"), vec!["raw-arg"]);
    }

    #[test]
    fn shell_host_builder_wires_dispatcher_and_anchors_without_wayland() {
        let hub = ServiceHub::offline();
        let host = ShellHost::new(hub)
            .with_cutouts(DisplayCutouts::empty())
            .with_launcher_panel_id("launcher");
        assert!(host.bar_anchors().is_empty());
        let dispatcher = host.dispatcher();
        dispatcher.dispatch(ShellAction::CycleLayout);
        dispatcher.dispatch(ShellAction::Quit);
        // Verify queued actions landed in the host's calloop channel cleanly.
        let rx = host.action_rx.expect("action channel present");
        assert_eq!(rx.try_recv().expect("action 1"), ShellAction::CycleLayout);
        assert_eq!(rx.try_recv().expect("action 2"), ShellAction::Quit);
    }
}
