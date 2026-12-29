// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle, channel};
use calloop_wayland_source::WaylandSource;
use kylver_kit::{apply_shell_fonts_to_runtime, register_shell_fonts_on_runtime, shell_fonts};
use kylver_services::kylver_config_dir;
use wayland_client::{Connection, EventQueue, QueueHandle};
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::{
    self, ZxdgToplevelDecorationV1,
};

use super::{
    ACTIVE_TICK, CpuPanelRuntime, IDLE_POLL_TICK, KeyRepeatInfo, KylverRuneSurfaceV1, LoopData,
    MAX_SURFACE_DIMENSION, MISSING_COMPOSITOR_ERROR, SettingsState, WaylandAppState, wl_surface,
    xdg_surface, xdg_toplevel,
};
use crate::host::{KylverSettingsHost, LiveSettingsHost};
use crate::instance::{PendingFocusRequest, SingleInstanceServer};
use crate::state::PageTarget;
use crate::view::view;
use crate::watcher::{ConfigChange, ConfigWatcher};
use crate::{APP_ID, MIN_HEIGHT, MIN_WIDTH};

pub fn run_wayland_settings(initial_target: PageTarget) -> Result<()> {
    let conn = Connection::connect_to_env()
        .context("failed to connect to Wayland display (is WAYLAND_DISPLAY set?)")?;
    let mut event_queue: EventQueue<WaylandAppState> = conn.new_event_queue();
    let qh = event_queue.handle();
    let mut wayland = WaylandAppState::new();

    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    discover_globals(&mut event_queue, &mut wayland, &qh)?;
    let Window {
        wl_surface,
        xdg_surface,
        xdg_toplevel,
        _toplevel_decoration,
        _fractional_scale,
        rune_surface,
    } = create_window(&wayland, &qh)?;
    // Initial empty commit triggers initial xdg_toplevel + xdg_surface configure.
    wl_surface.commit();
    event_queue
        .roundtrip(&mut wayland)
        .context("initial xdg_surface configure roundtrip failed")?;

    let initial_w = wayland.pending_width.clamp(1, MAX_SURFACE_DIMENSION);
    let initial_h = wayland.pending_height.clamp(1, MAX_SURFACE_DIMENSION);

    let runtime = create_runtime(initial_target, initial_w, initial_h, &rune_surface)?;
    let (_instance_guard, instance_rx) = start_instance_server();
    let (_watcher_guard, watcher_rx) = start_watcher();
    let event_loop: EventLoop<'static, LoopData> =
        EventLoop::try_new().context("failed to create calloop event loop")?;
    let loop_handle = event_loop.handle();
    let loop_signal = event_loop.get_signal();

    let a11y = create_a11y_channel(&loop_handle)?;
    register_sources(
        &loop_handle,
        WaylandSource::new(conn.clone(), event_queue),
        instance_rx,
        watcher_rx,
    )?;
    let data = LoopData {
        conn,
        qh,
        wayland,
        wl_surface,
        xdg_surface,
        rune_surface,
        runtime,
        a11y,
        logical_width: initial_w,
        logical_height: initial_h,
        scale: 1.0,
        repeat_info: KeyRepeatInfo::default(),
        held_key: None,
        last_frame_at: Instant::now(),
        last_hardware_poll: None,
        last_hdr_revert_poll: None,
        last_polled_page: None,
        hardware_poll_token: None,
        hardware_poll_cadence: None,
        loop_handle,
        loop_signal,
    };

    run_settings_loop(event_loop, data, xdg_toplevel)
}

fn run_settings_loop(
    mut event_loop: EventLoop<'static, LoopData>,
    mut data: LoopData,
    xdg_toplevel: xdg_toplevel::XdgToplevel,
) -> Result<()> {
    // Process any events captured during initial roundtrip, render the opening frame, and arm
    // the adaptive hardware-polling timer only if the opening page requires it.
    data.dispatch_and_render();
    #[cfg(all(feature = "private-qa", debug_assertions))]
    if let Some(frames) = &data.wayland.pixels {
        frames.check()?;
    }
    event_loop
        .run(None, &mut data, LoopData::dispatch_and_render)
        .context("kylver-settings calloop event loop failed")?;

    shutdown_window(data, xdg_toplevel)?;
    Ok(())
}

fn shutdown_window(mut data: LoopData, xdg_toplevel: xdg_toplevel::XdgToplevel) -> Result<()> {
    let mut runtime = data.runtime;
    let _ = runtime.update_state(|state, tx| {
        state.flush_pending_slider_commits(tx);
        state.notify_calibration_window_closed();
        state.clear_display_identify();
        state.stop_audio_mic_monitor();
        false
    });
    data.runtime = runtime;
    // Cleanly tear down protocol proxies in reverse dependency order.
    teardown_window(data, xdg_toplevel)
}

fn teardown_window(data: LoopData, xdg_toplevel: xdg_toplevel::XdgToplevel) -> Result<()> {
    data.rune_surface.destroy();
    xdg_toplevel.destroy();
    data.xdg_surface.destroy();
    data.wl_surface.destroy();
    let _ = data.conn.flush();
    #[cfg(all(feature = "private-qa", debug_assertions))]
    if let Some(frames) = &data.wayland.pixels {
        frames.check()?;
    }
    Ok(())
}

fn discover_globals(
    event_queue: &mut EventQueue<WaylandAppState>,
    wayland: &mut WaylandAppState,
    qh: &QueueHandle<WaylandAppState>,
) -> Result<()> {
    // Roundtrip 1 discovers globals; roundtrip 2 populates seat capabilities & data device.
    event_queue
        .roundtrip(wayland)
        .context("Wayland registry roundtrip failed")?;
    if wayland.seat.is_some()
        && let (Some(ddm), Some(seat)) = (&wayland.data_device_manager, &wayland.seat)
    {
        wayland.data_device = Some(ddm.get_data_device(seat, qh, ()));
    }
    event_queue
        .roundtrip(wayland)
        .context("Wayland seat capabilities roundtrip failed")?;
    Ok(())
}

struct Window {
    wl_surface: wl_surface::WlSurface,
    xdg_surface: xdg_surface::XdgSurface,
    xdg_toplevel: xdg_toplevel::XdgToplevel,
    _toplevel_decoration: Option<ZxdgToplevelDecorationV1>,
    _fractional_scale: Option<WpFractionalScaleV1>,
    rune_surface: KylverRuneSurfaceV1,
}

fn create_window(wayland: &WaylandAppState, qh: &QueueHandle<WaylandAppState>) -> Result<Window> {
    let compositor = wayland
        .compositor
        .clone()
        .context("Wayland compositor did not advertise wl_compositor")?;
    let wm_base = wayland
        .wm_base
        .clone()
        .context("Wayland compositor did not advertise xdg_wm_base")?;
    let Some(rune_manager) = wayland.rune_manager.clone() else {
        bail!("{MISSING_COMPOSITOR_ERROR}");
    };

    let wl_surface = compositor.create_surface(qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&wl_surface, qh, ());
    let xdg_toplevel = xdg_surface.get_toplevel(qh, ());
    xdg_toplevel.set_app_id(APP_ID.to_owned());
    xdg_toplevel.set_title("Kylver Settings".to_owned());
    xdg_toplevel.set_min_size(MIN_WIDTH as i32, MIN_HEIGHT as i32);

    let _toplevel_decoration = wayland.decoration_manager.as_ref().map(|mgr| {
        let deco = mgr.get_toplevel_decoration(&xdg_toplevel, qh, ());
        deco.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        deco
    });
    let _fractional_scale = wayland
        .fractional_scale_manager
        .as_ref()
        .map(|mgr| mgr.get_fractional_scale(&wl_surface, qh, ()));

    let rune_surface = rune_manager.attach_surface(&wl_surface, qh, ());

    Ok(Window {
        wl_surface,
        xdg_surface,
        xdg_toplevel,
        _toplevel_decoration,
        _fractional_scale,
        rune_surface,
    })
}

fn create_runtime(
    initial_target: PageTarget,
    initial_w: u32,
    initial_h: u32,
    rune_surface: &KylverRuneSurfaceV1,
) -> Result<CpuPanelRuntime<SettingsState>> {
    // Initialize fonts, live host, SettingsState, and GPU-free CpuPanelRuntime.
    let fonts = shell_fonts();
    let host: Arc<dyn KylverSettingsHost> = Arc::new(LiveSettingsHost::new(Some(fonts)));
    let state = SettingsState::new(host, initial_target);
    let initial_families = state.look.families.clone();

    let mut runtime = CpuPanelRuntime::new(
        APP_ID,
        state,
        view,
        (initial_w as f32, initial_h as f32),
        1.0,
    )
    .context("failed to initialize GPU-free CpuPanelRuntime")?;
    runtime.runtime_mut().on_key = Some(SettingsState::handle_key);
    let _ = register_shell_fonts_on_runtime(runtime.runtime_mut(), Some(&initial_families));
    apply_shell_fonts_to_runtime(runtime.runtime_mut(), fonts, Some(&initial_families));

    // Attach initial memfd ring right away.
    rune_surface.attach_ring(runtime.ring_fd(), runtime.ring_byte_size());
    let _ = runtime.take_ring_reattach();
    Ok(runtime)
}

fn start_instance_server() -> (
    Option<SingleInstanceServer>,
    Option<channel::Channel<PendingFocusRequest>>,
) {
    match SingleInstanceServer::bind_default() {
        Ok((srv, rx)) => (Some(srv), Some(rx)),
        Err(err) => {
            tracing::warn!(error = %err, "could not bind single-instance socket; continuing");
            (None, None)
        }
    }
}

fn start_watcher() -> (
    Option<ConfigWatcher>,
    Option<channel::Channel<ConfigChange>>,
) {
    match kylver_config_dir().map(ConfigWatcher::spawn) {
        Some(Ok((guard, rx))) => (Some(guard), Some(rx)),
        Some(Err(err)) => {
            tracing::warn!(error = %err, "could not start config file watcher; continuing");
            (None, None)
        }
        None => (None, None),
    }
}

fn register_channel<T: 'static>(
    loop_handle: &LoopHandle<'static, LoopData>,
    rx: channel::Channel<T>,
    name: &str,
    handle: fn(&mut LoopData, T),
) -> Result<()> {
    loop_handle
        .insert_source(rx, move |ev, _, data| {
            if let channel::Event::Msg(message) = ev {
                handle(data, message);
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to insert {name} channel: {err}"))?;
    Ok(())
}

fn create_a11y_channel(
    loop_handle: &LoopHandle<'static, LoopData>,
) -> Result<super::accessibility::NativeAccessibility> {
    if !super::accessibility::native_a11y_enabled() {
        return Ok(super::accessibility::NativeAccessibility::disabled());
    }
    let (a11y_tx, a11y_rx) = channel::channel::<()>();
    let wake = Arc::new(move || {
        let _ = a11y_tx.send(());
    });
    register_channel(loop_handle, a11y_rx, "accessibility", |data, ()| {
        data.poll_and_render();
    })?;
    Ok(super::accessibility::NativeAccessibility::new(wake))
}

fn register_sources(
    loop_handle: &LoopHandle<'static, LoopData>,
    wayland_source: WaylandSource<WaylandAppState>,
    instance_rx: Option<channel::Channel<PendingFocusRequest>>,
    watcher_rx: Option<channel::Channel<ConfigChange>>,
) -> Result<()> {
    loop_handle
        .insert_source(wayland_source, |_, queue, data: &mut LoopData| {
            let count = queue.dispatch_pending(&mut data.wayland)?;
            data.dispatch_and_render();
            Ok(count)
        })
        .map_err(|err| anyhow::anyhow!("failed to insert WaylandSource into calloop: {err}"))?;

    // Single-instance focus/navigate channel.
    if let Some(rx) = instance_rx {
        register_channel(loop_handle, rx, "instance", LoopData::handle_focus_request)?;
    }

    // Live config watcher channel.
    if let Some(rx) = watcher_rx {
        register_channel(
            loop_handle,
            rx,
            "config watcher",
            LoopData::handle_config_change,
        )?;
    }

    // Periodic tick for animations, key repeat, blur commits, and async font discovery.
    loop_handle
        .insert_source(
            Timer::from_duration(ACTIVE_TICK),
            |_, _, data: &mut LoopData| {
                data.tick_key_repeat();
                data.poll_and_render();
                data.sync_hardware_poll_timer();
                let active = data.runtime.needs_frame()
                    || data.held_key.is_some()
                    || data
                        .runtime
                        .inspect_state(|s| s.has_pending_slider_commits());
                TimeoutAction::ToDuration(if active { ACTIVE_TICK } else { IDLE_POLL_TICK })
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to insert frame timer: {err}"))?;
    Ok(())
}
