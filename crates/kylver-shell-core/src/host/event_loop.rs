// SPDX-License-Identifier: MIT

//! Set up calloop sources and manage startup, dispatch and shutdown.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use calloop::channel::{self, Channel, Event as ChannelEvent};
use calloop::generic::Generic;
use calloop::ping::{self, PingSource};
use calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction};
use calloop_wayland_source::WaylandSource;
use kylver_protocol::ipc::{sd_notify_ready, sd_notify_stopping};
use kylver_services::ShellSnapshot;
use kylver_services::idle::default_stay_awake_path;
use kylver_services::launcher::actions::reap_exited_children;
use wayland_client::Connection;

use crate::idle_daemon::IdleDaemon;
use crate::signals::ShutdownSignalWatcher;
use crate::surface::{PanelDriver, ShellAction, ShellDispatcher};
use crate::wayland::{WaylandShellClient, WaylandShellState};

use super::activity::initial_activity_service_readiness;
use super::launch::reap_host_children;
use super::transport::HostTransport;
use super::{
    ClipboardCopyResult, DeferredShellReply, HostRuntime, LaunchOutcome, MountedPanel, ShellHost,
    ShellHostError,
};

impl ShellHost {
    /// Connects to the compositor via `WAYLAND_SOCKET` or `WAYLAND_DISPLAY` and runs the shell
    /// `calloop` event loop until [`ShellAction::Quit`], [`ShellAction::QuitSession`], a POSIX
    /// shutdown signal (`SIGTERM`, `SIGINT`, `SIGHUP`), or compositor disconnect.
    ///
    /// # Errors
    /// Returns [`ShellHostError`] if connecting, binding `kylver_shell_manager_v1`, installing
    /// signal handlers, or running the event loop fails.
    pub fn run(self) -> Result<(), ShellHostError> {
        let client = WaylandShellClient::connect_to_env()?;
        self.run_with_client(client, false)
    }

    pub fn run_offline(self) -> Result<(), ShellHostError> {
        let inherited = std::env::var("WAYLAND_SOCKET").is_ok();
        let client = WaylandShellClient::connect_to_env()?;
        let observe = inherited && self.hub.sync().is_offline();
        self.run_with_client(client, observe)
    }

    /// Runs the shell event loop on an already-connected Wayland [`Connection`] (ideal for
    /// socketpair integration tests).
    ///
    /// # Errors
    /// Returns [`ShellHostError`] if initial protocol setup, signal handler installation, or loop
    /// dispatch fails.
    pub fn run_with_connection(self, connection: Connection) -> Result<(), ShellHostError> {
        let client = WaylandShellClient::from_connection(connection)?;
        self.run_with_client(client, false)
    }

    fn run_with_client(
        mut self,
        client: WaylandShellClient,
        observe: bool,
    ) -> Result<(), ShellHostError> {
        let (connection, event_queue, mut wayland_state) = client.into_parts();
        wayland_state.offline_observations = observe;
        let mut event_loop: EventLoop<HostRuntime<WaylandShellState>> = EventLoop::try_new()?;
        let loop_handle = event_loop.handle();

        let signal_watcher =
            Arc::new(ShutdownSignalWatcher::install().map_err(ShellHostError::Signal)?);

        let action_rx = self
            .action_rx
            .take()
            .unwrap_or_else(|| channel::channel().1);
        let dispatcher = self.dispatcher();

        let (snapshot_tx, snapshot_rx) = channel::channel::<Arc<ShellSnapshot>>();
        self.hub.subscribe_arc(move |snap| {
            let _ = snapshot_tx.send(Arc::clone(snap));
        });
        self.hub.start_background_watchers();

        // Retain the builder’s service and action channel handles through shutdown.
        let _keep_alive = (self.hub.clone(), self.action_tx.clone());
        let mut panels = std::mem::take(&mut self.global_panels);
        let (mut runtime, reply_channels) = self.build_runtime(wayland_state, dispatcher, true);
        let a11y_source = install_a11y_ping(&mut runtime)?;
        runtime.mount_initial_panels(&mut panels);
        // Arm initial ext-idle-notify-v1 timeout stages and process any events captured during the
        // initial roundtrip (e.g. initial state_snapshot or theme_changed) before entering the
        // steady-state loop.
        runtime.arm_idle_timers();
        runtime.sync_clock_precision();
        runtime.sync_activity_snapshot_if_changed(true);
        runtime.sync_app_catalog_if_changed(true);
        runtime.process_wayland_events();
        runtime.apply_service_snapshot(runtime.hub.snapshot_arc());
        runtime.commit_pending_frames();
        let _ = connection.flush();

        let wayland_source = WaylandSource::new(connection.clone(), event_queue);
        loop_handle
            .insert_source(
                wayland_source,
                |_, queue, rt: &mut HostRuntime<WaylandShellState>| {
                    let count = queue.dispatch_pending(&mut rt.wayland)?;
                    rt.process_wayland_events();
                    Ok(count)
                },
            )
            .map_err(|err| err.error)?;

        register_actions(&loop_handle, action_rx, connection.clone())?;
        loop_handle
            .insert_source(
                snapshot_rx,
                |event, _, rt: &mut HostRuntime<WaylandShellState>| {
                    if let ChannelEvent::Msg(snapshot) = event {
                        rt.apply_service_snapshot(snapshot);
                    }
                },
            )
            .map_err(|err| err.error)?;

        register_replies(&loop_handle, reply_channels.sync_rx, connection.clone())?;
        register_async_sources(
            &loop_handle,
            reply_channels.clipboard_rx,
            reply_channels.launch_rx,
        )?;
        if let Some(source) = a11y_source {
            register_a11y_source(&loop_handle, source)?;
        }
        register_signal_source(&loop_handle, signal_watcher)?;

        run_event_loop(&mut event_loop, &mut runtime, || connection.flush())
    }

    fn initial_idle(&self, initial_snapshot: &ShellSnapshot) -> IdleDaemon {
        let stay_awake_path = self
            .hub
            .idle()
            .flag_path()
            .map(Path::to_path_buf)
            .unwrap_or_else(default_stay_awake_path);
        let mut idle_daemon = IdleDaemon::new(&initial_snapshot.config.idle, stay_awake_path);
        let _ = idle_daemon.on_idle_snapshot(&initial_snapshot.idle);
        let _ = idle_daemon.on_power_snapshot(&initial_snapshot.power);
        idle_daemon.sync_to_service(self.hub.idle());
        idle_daemon
    }

    fn build_runtime(
        self,
        wayland_state: WaylandShellState,
        dispatcher: ShellDispatcher,
        snapshot_channel_active: bool,
    ) -> (HostRuntime<WaylandShellState>, RuntimeReplyChannels) {
        let initial_snapshot = self.hub.snapshot_arc();
        let initial_slices = initial_snapshot.slices;
        let initial_outputs = wayland_state.outputs();

        let idle_daemon = self.initial_idle(&initial_snapshot);
        let activity_dispatcher = dispatcher.clone();
        self.hub.idle().subscribe_user_activity(move || {
            activity_dispatcher.dispatch(ShellAction::SimulateUserActivity);
        });
        self.tooltips
            .set_style_from_tokens(&initial_snapshot.theme.tokens);

        let (senders, channels) = RuntimeReplyChannels::new();
        let readiness = initial_activity_service_readiness(
            self.hub.is_session_services_running(),
            &initial_snapshot,
            initial_slices,
        );
        let args = RuntimeBuildArgs {
            wayland: wayland_state,
            dispatcher,
            senders,
            idle_daemon,
            outputs: initial_outputs,
            latest_snapshot: initial_snapshot,
            snapshot_channel_active,
            readiness,
        };
        (self.assemble_runtime(args), channels)
    }

    fn assemble_runtime(mut self, args: RuntimeBuildArgs) -> HostRuntime<WaylandShellState> {
        let last_slices = args.latest_snapshot.slices;
        HostRuntime {
            observation: None,
            a11y_wake: None,
            hub: self.hub,
            wayland: args.wayland,
            dispatcher: args.dispatcher,
            sync_reply_tx: Some(args.senders.sync_tx),
            clipboard_reply_tx: Some(args.senders.clipboard_tx),
            clipboard_copy_seq: 0,
            launch_reply_tx: Some(args.senders.launch_tx),
            launch_seq: 0,
            pin_result_seq: 0,
            bar_factory: self.bar_factory.take(),
            cutouts: self.cutouts,
            bar_anchors: self.bar_anchors,
            popups: self.popups,
            last_luau_popout: None,
            active_modal: self.active_modal,
            ext_configs: self.ext_configs,
            extensions: self.extensions.take(),
            tooltips: self.tooltips,
            idle_daemon: args.idle_daemon,
            launcher_panel_id: self.launcher_panel_id,
            launcher_provider_diagnostics: kylver_services::LauncherProviderDiagnostics::default(),
            notified_launcher_conflict_keys: std::collections::BTreeSet::new(),
            outputs: args.outputs,
            configured_geometry: BTreeMap::new(),
            panels: BTreeMap::new(),
            latest_snapshot: args.latest_snapshot,
            snapshot_channel_active: args.snapshot_channel_active,
            last_slices,
            last_activity_snapshot: None,
            last_app_catalog: None,
            activity_pipewire_ready: args.readiness.0,
            activity_media_ready: args.readiness.1,
            activity_tray_ready: args.readiness.2,
            bar_hidden: false,
            held_repeat: None,
            hovered_panel_id: None,
            hovered_panel_surface: None,
            tooltip_source_panel_id: None,
            focused_keyboard_panel: None,
            focused_ime_panel: None,
            hdr_ab_bypass_window: None,
            should_quit: false,
            session_quit_requested: false,
            #[cfg(test)]
            settings_socket_override: None,
            #[cfg(test)]
            settings_bin_override: None,
            #[cfg(test)]
            launched_desktop_apps: None,
            #[cfg(test)]
            clipboard_override: None,
            #[cfg(test)]
            launch_override: None,
            #[cfg(test)]
            audio_test_sound_override: None,
        }
    }
}

struct RuntimeBuildArgs {
    wayland: WaylandShellState,
    dispatcher: ShellDispatcher,
    senders: RuntimeReplySenders,
    idle_daemon: IdleDaemon,
    outputs: BTreeMap<u32, crate::surface::OutputInfo>,
    latest_snapshot: Arc<ShellSnapshot>,
    snapshot_channel_active: bool,
    readiness: (bool, bool, bool),
}

struct RuntimeReplySenders {
    sync_tx: calloop::channel::Sender<DeferredShellReply>,
    clipboard_tx: calloop::channel::Sender<ClipboardCopyResult>,
    launch_tx: calloop::channel::Sender<LaunchOutcome>,
}

struct RuntimeReplyChannels {
    sync_rx: Channel<DeferredShellReply>,
    clipboard_rx: Channel<ClipboardCopyResult>,
    launch_rx: Channel<LaunchOutcome>,
}

impl RuntimeReplyChannels {
    fn new() -> (RuntimeReplySenders, Self) {
        let (sync_tx, sync_rx) = channel::channel();
        let (clipboard_tx, clipboard_rx) = channel::channel();
        let (launch_tx, launch_rx) = channel::channel();
        (
            RuntimeReplySenders {
                sync_tx,
                clipboard_tx,
                launch_tx,
            },
            Self {
                sync_rx,
                clipboard_rx,
                launch_rx,
            },
        )
    }
}

impl<T: HostTransport> HostRuntime<T> {
    fn exiting_session(&self) -> bool {
        self.should_quit || self.session_quit_requested
    }

    fn mount_initial_panels(&mut self, panels: &mut Vec<Box<dyn PanelDriver>>) {
        // Mount registered global panels (e.g. StartMenu) and per-output status bars.
        for driver in panels.drain(..) {
            let panel_id = driver.spec().panel_id.clone();
            if let Err(err) = self.mount_panel(driver, None) {
                tracing::error!(
                    target: super::LOG_TARGET,
                    panel_id = %panel_id,
                    error = %err,
                    "failed to mount global shell panel; continuing with remaining surfaces"
                );
            }
        }
        self.reconcile_bar_outputs();
    }

    fn shutdown(&mut self) {
        self.held_repeat = None;
        self.hovered_panel_id = None;
        self.hovered_panel_surface = None;
        self.tooltip_source_panel_id = None;
        self.focused_keyboard_panel = None;
        self.focused_ime_panel = None;
        self.hub.stop();
        let panels: Vec<MountedPanel> = std::mem::take(&mut self.panels).into_values().collect();
        for mut panel in panels {
            panel.a11y = None;
            let key = panel.wayland.surface_key();
            self.wayland.unregister_surface(&key);
            drop(panel.wayland);
        }
    }
}

fn register_actions(
    loop_handle: &LoopHandle<'_, HostRuntime<WaylandShellState>>,
    action_rx: Channel<ShellAction>,
    action_conn: Connection,
) -> Result<(), ShellHostError> {
    loop_handle
        .insert_source(
            action_rx,
            move |event, _, rt: &mut HostRuntime<WaylandShellState>| match event {
                ChannelEvent::Msg(action) => {
                    let was_quit_requested = rt.session_quit_requested;
                    rt.handle_action(action);
                    if !was_quit_requested && rt.session_quit_requested {
                        flush_quit(rt, &action_conn);
                    }
                }
                ChannelEvent::Closed => rt.should_quit = true,
            },
        )
        .map_err(|err| err.error)?;
    Ok(())
}

fn flush_quit(rt: &mut HostRuntime<WaylandShellState>, conn: &Connection) {
    if let Err(err) = conn.flush() {
        if is_would_block(&err) {
            tracing::debug!(
                target: super::LOG_TARGET,
                error = %err,
                "Wayland flush after quit_session returned WouldBlock; retrying on event loop"
            );
        } else {
            tracing::info!(
                target: super::LOG_TARGET,
                error = %err,
                "Wayland flush after quit_session saw closed socket; exiting shell"
            );
            rt.should_quit = true;
        }
    }
}

fn register_replies(
    loop_handle: &LoopHandle<'_, HostRuntime<WaylandShellState>>,
    sync_reply_rx: Channel<DeferredShellReply>,
    reply_conn: Connection,
) -> Result<(), ShellHostError> {
    loop_handle
        .insert_source(
            sync_reply_rx,
            move |event, _, rt: &mut HostRuntime<WaylandShellState>| {
                if let ChannelEvent::Msg(reply) = event {
                    rt.wayland.shell_reply(reply.seq, reply.ok, &reply.payload);
                    if let Err(err) = reply_conn.flush()
                        && !is_would_block(&err)
                    {
                        tracing::debug!(
                            target: super::LOG_TARGET,
                            error = %err,
                            "Wayland flush after deferred sync shell_reply failed"
                        );
                    }
                }
            },
        )
        .map_err(|err| err.error)?;
    Ok(())
}

fn install_a11y_ping<T: HostTransport>(
    runtime: &mut HostRuntime<T>,
) -> Result<Option<PingSource>, ShellHostError> {
    if !crate::a11y::at_bridge_enabled() {
        return Ok(None);
    }
    let (ping, source) = ping::make_ping().map_err(calloop::Error::IoError)?;
    runtime.a11y_wake = Some(ping);
    Ok(Some(source))
}

pub(super) fn register_a11y_source<T: HostTransport>(
    loop_handle: &LoopHandle<'_, HostRuntime<T>>,
    source: PingSource,
) -> Result<(), ShellHostError> {
    loop_handle
        .insert_source(source, |(), (), rt: &mut HostRuntime<T>| {
            rt.flush_a11y();
        })
        .map_err(|err| err.error)?;
    Ok(())
}

fn register_async_sources(
    loop_handle: &LoopHandle<'_, HostRuntime<WaylandShellState>>,
    clipboard_rx: Channel<ClipboardCopyResult>,
    launch_rx: Channel<LaunchOutcome>,
) -> Result<(), ShellHostError> {
    register_channel(loop_handle, clipboard_rx, |rt, result| {
        rt.handle_clipboard_copy_result(result);
    })?;
    register_channel(loop_handle, launch_rx, |rt, outcome| {
        rt.handle_launch_outcome(outcome);
    })?;
    Ok(())
}

fn register_channel<M: 'static>(
    loop_handle: &LoopHandle<'_, HostRuntime<WaylandShellState>>,
    rx: Channel<M>,
    mut on_msg: impl FnMut(&mut HostRuntime<WaylandShellState>, M) + 'static,
) -> Result<(), ShellHostError> {
    loop_handle
        .insert_source(
            rx,
            move |event, _, rt: &mut HostRuntime<WaylandShellState>| {
                if let ChannelEvent::Msg(msg) = event {
                    on_msg(rt, msg);
                }
            },
        )
        .map_err(|err| err.error)?;
    Ok(())
}

fn is_would_block(err: &wayland_client::backend::WaylandError) -> bool {
    matches!(
        err,
        wayland_client::backend::WaylandError::Io(io_err)
            if io_err.kind() == std::io::ErrorKind::WouldBlock
    )
}

pub(super) fn register_signal_source<T: HostTransport>(
    loop_handle: &LoopHandle<'_, HostRuntime<T>>,
    watcher: Arc<ShutdownSignalWatcher>,
) -> Result<(), ShellHostError> {
    let poll_fd = watcher.poll_fd().map_err(ShellHostError::Signal)?;
    loop_handle
        .insert_source(
            Generic::new(poll_fd, Interest::READ, Mode::Level),
            move |_, _, rt: &mut HostRuntime<T>| {
                let (signal, eof) = watcher.drain_signal_status();
                if let Some(signal) = signal {
                    tracing::info!(
                        target: super::LOG_TARGET,
                        signal = signal.as_str(),
                        "received POSIX shutdown signal; shutting down kylver-shell cleanly"
                    );
                    rt.should_quit = true;
                }
                if eof {
                    Ok(PostAction::Remove)
                } else {
                    Ok(PostAction::Continue)
                }
            },
        )
        .map_err(|err| ShellHostError::EventLoop(err.error))?;
    Ok(())
}

pub(super) fn run_event_loop<T: HostTransport>(
    event_loop: &mut EventLoop<'_, HostRuntime<T>>,
    runtime: &mut HostRuntime<T>,
    mut flush_wayland: impl FnMut() -> Result<(), wayland_client::backend::WaylandError>,
) -> Result<(), ShellHostError> {
    sd_notify_ready("kylver-shell running");

    let mut loop_result = Ok(());
    while !runtime.should_quit {
        let timeout = runtime.next_timeout(Instant::now());
        if let Err(err) = event_loop.dispatch(timeout, runtime) {
            loop_result = dispatch_error(err, runtime.session_quit_requested);
            break;
        }

        if runtime.should_quit {
            break;
        }

        let now = Instant::now();
        runtime.tick_timers(now);
        runtime.process_wayland_events();
        runtime.commit_pending_frames();
        let _ = reap_exited_children();
        reap_host_children();

        if runtime.should_quit {
            break;
        }

        if let Err(err) = flush_wayland()
            && !retry_flush(err, runtime.session_quit_requested)
        {
            break;
        }
    }

    sd_notify_stopping();
    runtime.shutdown();
    let _ = flush_wayland();

    if runtime.exiting_session() {
        Ok(())
    } else {
        loop_result
    }
}

fn dispatch_error(err: calloop::Error, quit_requested: bool) -> Result<(), ShellHostError> {
    if quit_requested {
        tracing::info!(
            target: super::LOG_TARGET,
            error = %err,
            "Wayland compositor disconnected after quit_session; shutting down shell cleanly"
        );
        Ok(())
    } else {
        tracing::warn!(target: super::LOG_TARGET, error = %err, "Wayland/calloop dispatch ended; shutting down shell");
        Err(ShellHostError::EventLoop(err))
    }
}

fn retry_flush(err: wayland_client::backend::WaylandError, quit_requested: bool) -> bool {
    if is_would_block(&err) {
        tracing::debug!(
            target: super::LOG_TARGET,
            error = %err,
            "Wayland flush returned WouldBlock; continuing event loop"
        );
        return true;
    }
    if quit_requested {
        tracing::info!(
            target: super::LOG_TARGET,
            error = %err,
            "Wayland connection closed after quit_session; shutting down shell cleanly"
        );
    } else {
        tracing::warn!(target: super::LOG_TARGET, error = %err, "Wayland connection closed; shutting down shell");
    }
    false
}
