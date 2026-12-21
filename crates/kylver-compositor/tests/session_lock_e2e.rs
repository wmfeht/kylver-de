// SPDX-License-Identifier: MIT

//! End-to-end tests for `ext-session-lock-v1`, scene censoring, input isolation,
//! control and screencopy lockdown, crash recovery, and the built-in shell locker.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use kylver_compositor::{
    BackendKind, CompositorConfig, LockerPollOutcome, LockerSupervisor, ShellOwnershipMode,
    spawn_headless,
};
use kylver_core::{Action, SessionLockPhase, Size};
use kylver_protocol::ipc::OutputSummary;
use rustix::process::{Pid, Signal, kill_process};
use smithay::utils::Point;
use tempfile::TempDir;
use wgpu::TextureUsages;

#[path = "session_lock_e2e/events.rs"]
mod events;
#[path = "session_lock_e2e/lockdown.rs"]
mod lockdown;
#[path = "session_lock_e2e/render.rs"]
mod render;
#[path = "session_lock_e2e/rune_frames.rs"]
mod rune_frames;
#[path = "session_lock_e2e/supervisor.rs"]
mod supervisor;
#[path = "session_lock_e2e/wayland.rs"]
mod wayland;

use events::Role;
use render::Renderer;
use rune_frames::{LockLabel, warm_recycled_renderer_with_text};
use supervisor::{ShellServer, resolve_or_build_shell_binary};
use wayland::{Client, Server};

#[test]
fn full_lock_lifecycle_llvmpipe_pixel_readback() {
    let size = (320, 200);
    let mut renderer = Renderer::new();
    let target = renderer.target("lock-e2e-target", size, TextureUsages::empty());
    let mut server = Server::new("kylver-lock-lifecycle-e2e", size, true);

    let (mut app, window) = server.open_app();
    assert!(app.events.configured);
    let _buffer = app.attach_solid(&window.surface, size, [240, 20, 20, 255]);
    window
        .surface
        .damage_buffer(0, 0, size.0 as i32, size.1 as i32);
    window.surface.commit();
    app.pump(&mut server);
    server.settle_animations();
    renderer
        .render(&mut server.state, &target)
        .assert_red_window("show");

    let (mut locker, lock) = server.request_lock();
    assert!(
        !locker.events.locked,
        "locker must NOT receive ext_session_lock_v1::locked before locked frame presents"
    );
    server.assert_before_surface_commit(SessionLockPhase::Locking);
    renderer
        .render(&mut server.state, &target)
        .assert_black("locked before surface commit");

    locker.present_locked_frame(&mut server);
    assert!(
        locker.events.locked,
        "locker must receive ext_session_lock_v1::locked after locked frame presents"
    );
    server.assert_before_surface_commit(SessionLockPhase::Locked);

    let surface = locker.create_surface();
    let rune = locker
        .events
        .rune_manager
        .as_ref()
        .expect("kylver_rune_surface_manager_v1")
        .attach_surface(&surface, &locker.qh, ());
    let lock_surface = locker.assign_lock(&lock, surface);
    locker.pump(&mut server);
    let (_, w, h) = locker
        .events
        .last_configure
        .expect("lock surface must receive initial configure");
    assert_eq!((w, h), size);
    let _writer = rune_frames::commit_cyan_lock(&rune, &lock_surface.surface, (w, h));
    locker.pump(&mut server);
    assert!(
        server.state.is_session_lock_secure(),
        "lock must be secure once kylver_rune_surface_v1 lock surface commits"
    );
    renderer
        .render(&mut server.state, &target)
        .assert_cyan_lock();

    lock.unlock_and_destroy();
    locker.pump(&mut server);
    server.assert_phase(SessionLockPhase::Unlocked);
    assert!(!server.state.is_session_lock_secure());
    renderer
        .render(&mut server.state, &target)
        .assert_red_window("restore");
}

#[test]
fn exclusive_input_isolation_while_locked() {
    let mut server = Server::new("kylver-lock-input-isolation-e2e", (1280, 720), true);
    let (mut app, window) = server.open_app();
    let _buffer = app.attach_solid(&window.surface, (800, 600), [80, 120, 200, 255]);
    window.surface.commit();
    app.pump(&mut server);

    let mut shell = server.connect(Role::ShellBar);
    let _bar = shell.mount_bar(&mut server);
    let (mut locker, lock) = server.request_lock();
    assert!(!locker.events.locked);
    locker.present_locked_frame(&mut server);
    assert!(locker.events.locked);
    let _surface = locker.commit_shm_lock(&mut server, &lock, [20, 30, 50, 255]);

    // Drain focus-leave events on all three connections before resetting counters.
    for client in [&mut app, &mut shell, &mut locker] {
        client.pump(&mut server);
    }
    for client in [&mut app, &mut shell, &mut locker] {
        client.events.input = Default::default();
    }
    lockdown::inject_input(&mut server.state);
    for client in [&mut app, &mut shell, &mut locker] {
        client.pump(&mut server);
    }

    app.events.input.assert_silent("background Wayland client");
    shell.events.input.assert_silent("kylver-shell bar");
    assert!(
        locker.events.input.keys >= 2,
        "lock surface must receive keyboard press & release while locked, got {}",
        locker.events.input.keys
    );
    assert!(
        locker.events.input.pointer >= 4,
        "lock surface must receive pointer motion & clicks while locked, got {}",
        locker.events.input.pointer
    );
}

#[test]
fn keybind_ipc_and_screencopy_lockdown_while_locked() {
    let tmp = TempDir::new().expect("tempdir");
    let wayland_sock = tmp.path().join("kylver-lockdown-e2e.sock");
    let control_sock = tmp.path().join("kylver-lockdown-ctl.sock");
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        layouts_dir: Some(layouts_dir),
        workflows_dir: Some(workflows_dir),
        control_socket: Some(control_sock.clone()),
        user_theme_path: Some(tmp.path().join("theme.toml")),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");

    let mut app = Client::headless(&handle, Role::App);
    let window = app.open_window();
    app.roundtrip("app configure");
    let _buffer = app.attach_solid(&window.surface, (640, 480), [40, 80, 120, 255]);
    window.surface.commit();
    app.roundtrip("app commit");
    let before_snap = handle.compositor_snapshot().expect("snapshot before lock");
    assert_eq!(before_snap.windows.len(), 1, "app window must be open");

    let mut locker = Client::headless(&handle, Role::Locker);
    let lock = locker.lock();
    locker.wait_for_headless_lock();
    assert!(
        locker.events.locked,
        "headless backend frame tick must present locked frame and emit locked()"
    );
    let surface = locker.assign_lock(&lock, locker.create_surface());
    locker.roundtrip("lock surface configure");
    let _lock_buffer = locker.commit_configured_buffer(&surface, [10, 15, 25, 255]);
    locker.roundtrip("lock commit");

    lockdown::check_keybinds(&handle);
    lockdown::check_blocked_requests(&control_sock);
    lockdown::check_status_requests(&control_sock);
    let mut probe = Client::headless(&handle, Role::Screencopy);
    lockdown::check_screencopy(&mut probe);

    lock.unlock_and_destroy();
    let _ = locker.queue.roundtrip(&mut locker.events);
}

#[test]
fn crash_resilience_dead_man_switch_and_reacquire() {
    let size = (256, 160);
    let mut renderer = Renderer::new();
    let target = renderer.target("lock-crash-e2e-target", size, TextureUsages::empty());
    let mut server = Server::new("kylver-lock-crash-e2e", size, true);
    let (mut app, window) = server.open_app();
    let _buffer = app.attach_solid(&window.surface, size, [235, 25, 25, 255]);
    window.surface.commit();
    app.pump(&mut server);
    server.settle_animations();

    {
        let (mut first, lock) = server.request_lock();
        assert!(!first.events.locked);
        first.present_locked_frame(&mut server);
        assert!(first.events.locked);
        let _green = first.commit_shm_lock(&mut server, &lock, [20, 220, 60, 255]);
        let center = renderer.render(&mut server.state, &target).center();
        assert!(
            center[1] > 180 && center[0] < 60,
            "expected green lock surface, got {center:?}"
        );
        // Drop the first connection WITHOUT calling unlock_and_destroy.
    }
    server.dispatch_disconnect();
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::LockedCrashed,
        "dead locker must transition to LockedCrashed, NEVER Unlocked"
    );
    assert!(!server.state.is_session_lock_secure());
    renderer
        .render(&mut server.state, &target)
        .assert_black("after locker crash");
    let (_ipc_tmp, _ipc_server) = lockdown::check_crashed_ipc(&mut server.state);

    let (mut replacement, lock) = server.request_lock();
    assert!(!replacement.events.locked);
    replacement.present_locked_frame(&mut server);
    assert!(
        replacement.events.locked && !replacement.events.finished,
        "replacement locker must acquire ext_session_lock_v1::locked cleanly after crash"
    );
    server.assert_phase(SessionLockPhase::Locked);
    let _blue = replacement.commit_shm_lock(&mut server, &lock, [40, 120, 240, 255]);
    lock.unlock_and_destroy();
    replacement.pump(&mut server);
    server.assert_phase(SessionLockPhase::Unlocked);
    let center = renderer.render(&mut server.state, &target).center();
    assert!(
        center[0] > 200 && center[1] < 50 && center[2] < 50,
        "red client window must return after replacement locker unlocks, got {center:?}"
    );
}

#[test]
fn built_in_locker_supervisor_spawns_kylver_shell_locker_and_respawns_on_crash() {
    let shell_bin = resolve_or_build_shell_binary();
    let tmp = TempDir::new().expect("tempdir");
    let mut shell = ShellServer::new(tmp.path(), "kylver-locker-e2e", (1280, 720), false);
    let mut supervisor =
        LockerSupervisor::with_defaults(Some(shell_bin)).with_extra_args(["--no-watchers"]);
    shell.server.state.dispatch(Action::LockSession);
    shell.server.assert_phase(SessionLockPhase::Locking);
    let first_outcome = shell.poll(&mut supervisor, Instant::now());
    let LockerPollOutcome::Spawned {
        pid: first_pid,
        spawn_count: 1,
    } = first_outcome
    else {
        panic!("expected Spawned(spawn_count=1), got {first_outcome:?}");
    };
    shell.wait_for_secure_lock(
        &mut supervisor,
        "real `kylver-shell --locker` must lock and commit Rune lock surface within timeout",
    );
    assert!(
        shell
            .server
            .state
            .rune_surfaces
            .surfaces()
            .any(|rec| rec.last_frame_seq.is_some_and(|seq| seq >= 1)),
        "kylver-shell --locker must commit a GPU-free kylver_rune_surface_v1 memfd frame"
    );

    let kill_pid =
        Pid::from_raw(i32::try_from(first_pid).expect("pid fits i32")).expect("valid positive pid");
    kill_process(kill_pid, Signal::KILL).expect("SIGKILL first locker");
    let retry_scheduled_at = shell.wait_for_retry(&mut supervisor);

    // Advance monotonic time past the 200 ms backoff.
    let respawn_outcome = shell.poll(
        &mut supervisor,
        retry_scheduled_at + Duration::from_millis(210),
    );
    let LockerPollOutcome::Spawned {
        pid: second_pid,
        spawn_count: 2,
    } = respawn_outcome
    else {
        panic!("expected replacement Spawned(spawn_count=2), got {respawn_outcome:?}");
    };
    assert_ne!(
        first_pid, second_pid,
        "replacement locker must be a fresh OS process"
    );
    shell.wait_for_secure_lock(
        &mut supervisor,
        "respawned `kylver-shell --locker` must re-acquire lock and commit lock surface",
    );
    supervisor.shutdown(Duration::from_secs(2));
    assert!(supervisor.child_pid().is_none());
}

#[test]
fn kylver_shell_locker_text_renders_crisply_with_recycled_renderer_and_pointer_burst() {
    let shell_bin = resolve_or_build_shell_binary();
    let tmp = TempDir::new().expect("tempdir");
    let size = (1280, 720);
    let mut shell = ShellServer::new(tmp.path(), "kylver-locker-text-e2e", size, true);
    let mut renderer = Renderer::recycled();
    let target = renderer.target("lock-text-e2e-target", size, TextureUsages::TEXTURE_BINDING);
    warm_recycled_renderer_with_text(
        &mut renderer.panels,
        "STATUS BAR WORKSPACE 1 2 3 CPU 99% MEM 88% NETWORK WIFI VOLUME",
    );
    let mut supervisor =
        LockerSupervisor::with_defaults(Some(shell_bin)).with_extra_args(["--no-watchers"]);
    shell.server.state.dispatch(Action::LockSession);
    let _ = shell.poll(&mut supervisor, Instant::now());

    // Deliver pointer Enter on the lock surface commit, before the first VSync.
    shell.server.state.pointer_location = Point::from((640.0, 360.0));
    shell.wait_for_pointer_burst();
    rune_frames::check_initial_text(&mut shell.server, &mut renderer, &target);
    rune_frames::check_deferred_text(&mut shell.server, &mut renderer, &target);
    supervisor.shutdown(Duration::from_secs(2));
}

#[test]
fn coalesced_rune_surface_commits_preserve_dirty_glyph_atlas_rows_on_recycled_renderer() {
    let size = (400, 160);
    let label = LockLabel::new(size);
    let reference = label.reference();
    assert!(
        reference.bright_pixels(0..size.0, 0..size.1, 180) > 150,
        "reference LOCKED 09:42 frame must contain crisp text pixels"
    );

    let mut server = Server::new("kylver-coalesced-atlas-test", size, true);
    let mut renderer = Renderer::recycled();
    warm_recycled_renderer_with_text(
        &mut renderer.panels,
        "STATUS BAR GARBAGE TEST TEXT 1234567890",
    );
    let target = renderer.target(
        "coalesced-atlas-target",
        size,
        TextureUsages::TEXTURE_BINDING,
    );

    // Create both surface roles before dispatching the lock request.
    let (socket, _peer) = server.insert_client(Role::Locker);
    let mut locker = Client::local(&mut server, socket, Role::Locker);
    let lock_mgr = locker
        .events
        .lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1");
    let comp = locker.events.compositor.clone().expect("wl_compositor");
    let out = locker.events.output.clone().expect("wl_output");
    let rune_mgr = locker
        .events
        .rune_manager
        .clone()
        .expect("kylver_rune_surface_manager_v1");
    let lock = lock_mgr.lock(&locker.qh, ());
    let surface = comp.create_surface(&locker.qh, ());
    let _lock_surface = lock.get_lock_surface(&surface, &out, &locker.qh, ());
    let rune = rune_mgr.attach_surface(&surface, &locker.qh, ());
    locker.pump(&mut server);
    assert!(!locker.events.locked);
    locker.present_locked_frame(&mut server);
    assert!(locker.events.locked);
    let (_, w, h) = locker.events.last_configure.expect("lock configure");
    assert_eq!((w, h), size);

    label.commit_burst(&rune, &surface);
    locker.pump(&mut server);
    assert!(server.state.is_session_lock_secure());
    rune_frames::assert_retained_glyph_rows(&server.state, &locker);

    let actual = renderer.render(&mut server.state, &target);
    assert_eq!(
        actual.rgba, reference.rgba,
        "coalesced commits between VSyncs must preserve Commit 1 dirty atlas rows with zero stale glyph bleed"
    );
    server.state.rune_surfaces.flush_frame_dones();
    locker.pump(&mut server);
    assert_eq!(
        locker.events.frame_dones,
        vec![(0, 1), (1, 2)],
        "both retained superseded commit and latest commit must be acknowledged after render"
    );
    lock.unlock_and_destroy();
    locker.pump(&mut server);
}

fn second_output(name: &str, (width, height): (u32, u32)) -> OutputSummary {
    OutputSummary {
        name: name.to_owned(),
        width,
        height,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: width as i32,
        y: 0,
        transform: 0,
        enabled: true,
        ..OutputSummary::default()
    }
}

#[test]
fn ext_session_lock_defers_locked_until_every_active_output_presents_locked_frame() {
    let size = (256, 160);
    let mut renderer = Renderer::new();
    let target = renderer.target(
        "issue-74-locked-present-target",
        size,
        TextureUsages::empty(),
    );
    let mut server = Server::new("kylver-issue-74-e2e", size, true);
    let out1 = server.state.primary_output().expect("primary output").id;
    let out2 = server.state.add_output(second_output("DP-2", size));
    let (mut locker, lock) = server.request_lock();
    assert!(
        !locker.events.locked,
        "locked() must NOT be sent immediately on lock() before locked frames present"
    );
    server.assert_phase(SessionLockPhase::Locking);

    renderer
        .render(&mut server.state, &target)
        .assert_black("output 1 locked frame");
    assert!(!server.state.mark_output_locked_frame_presented(out1));
    locker.pump(&mut server);
    assert!(
        !locker.events.locked,
        "locked() must NOT be sent after only output 1 presents while output 2 is pending"
    );

    renderer
        .render(&mut server.state, &target)
        .assert_black("output 2 locked frame");
    assert!(server.state.mark_output_locked_frame_presented(out2));
    locker.pump(&mut server);
    assert!(
        locker.events.locked,
        "locked() must fire once both active outputs have presented locked frames"
    );
    server.assert_phase(SessionLockPhase::Locked);
    lock.unlock_and_destroy();
    locker.pump(&mut server);
    server.assert_phase(SessionLockPhase::Unlocked);

    check_headless_multi_output_lock();
}

fn check_headless_multi_output_lock() {
    let tmp = TempDir::new().expect("tempdir");
    let sock_path = tmp.path().join("kylver-issue-74-headless.sock");
    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(sock_path.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");
    let _virtual_out2 = handle
        .add_virtual_output(second_output("HEADLESS-2", (1280, 720)))
        .expect("add second virtual output");
    let mut locker = Client::headless(&handle, Role::Locker);
    let lock = locker.lock();
    locker.wait_for_headless_lock();
    assert!(
        locker.events.locked && !locker.events.finished,
        "multi-output headless backend must deliver locked() after frame present tick"
    );
    lock.unlock_and_destroy();
    locker.roundtrip("headless unlock");
    handle.stop().expect("stop headless compositor");
}

#[test]
fn kylver_shell_locker_locks_4k_output_with_blurred_still_wallpaper_without_ring_rejection() {
    let shell_bin = resolve_or_build_shell_binary();
    let tmp = TempDir::new().expect("tempdir");
    let mut shell = ShellServer::with_wallpaper(tmp.path());
    // Leave watchers enabled so the locker loads the isolated theme and blur setting.
    let mut supervisor = LockerSupervisor::with_defaults(Some(shell_bin));
    shell.server.state.dispatch(Action::LockSession);
    shell.server.assert_phase(SessionLockPhase::Locking);
    let spawned = shell.poll(&mut supervisor, Instant::now());
    assert!(
        matches!(spawned, LockerPollOutcome::Spawned { spawn_count: 1, .. }),
        "expected initial Spawned outcome, got {spawned:?}"
    );
    shell.wait_for_secure_lock(
        &mut supervisor,
        "4K kylver-shell --locker with blurred still wallpaper must become lock-secure immediately",
    );
    let rune_rec = shell
        .server
        .state
        .rune_surfaces
        .surfaces()
        .find(|rec| rec.last_frame_seq.is_some_and(|seq| seq >= 1))
        .expect("expected committed kylver_rune_surface_v1 record on 4K lock output");
    assert_eq!(
        (rune_rec.logical_width, rune_rec.logical_height),
        (3840, 2160)
    );
    let layout = rune_rec
        .ring_layout
        .expect("4K lock surface must have a validated attached memfd ring");
    assert!(
        layout.image_region_bytes() > 0 && layout.image_region_bytes() <= 4 * 1024 * 1024,
        "4K lock surface with still wallpaper must upload compact blurred wallpaper via v2 ImageAtlas (<= 4 MiB per slot), got {} bytes",
        layout.image_region_bytes()
    );
    assert!(
        layout.total_byte_size() <= 24 * 1024 * 1024,
        "4K blurred lock ring must stay compact (<= 24 MiB), not 73 MiB; got {} bytes",
        layout.total_byte_size()
    );
    supervisor.shutdown(Duration::from_secs(2));
    assert!(supervisor.child_pid().is_none());
}

#[test]
fn kylver_shell_locker_recovers_to_wl_shm_when_rune_frame_done_never_arrives() {
    let shell_bin = resolve_or_build_shell_binary();
    let tmp = TempDir::new().expect("tempdir");
    // Tracking renderer buffers suppresses automatic headless frame_done.
    let mut shell = ShellServer::new(
        tmp.path(),
        "kylver-locker-ack-timeout-e2e",
        (1280, 720),
        true,
    );
    let mut supervisor =
        LockerSupervisor::with_defaults(Some(shell_bin)).with_extra_args(["--no-watchers"]);
    shell.server.state.dispatch(Action::LockSession);
    let spawned = shell.poll(&mut supervisor, Instant::now());
    assert!(
        matches!(spawned, LockerPollOutcome::Spawned { spawn_count: 1, .. }),
        "expected initial Spawned outcome, got {spawned:?}"
    );
    shell.wait_for_shm_fallback(&mut supervisor);
    supervisor.shutdown(Duration::from_secs(2));
    assert!(supervisor.child_pid().is_none());
}

#[test]
fn reconfigure_lock_surface_updates_fractional_scale_when_logical_size_unchanged() {
    let mut server = Server::new("kylver-lock-scale-same-logical", (2880, 1800), true);
    let primary_id = server.state.primary_output().expect("primary output").id;
    let initial = OutputSummary {
        name: "eDP-1".to_owned(),
        width: 2880,
        height: 1800,
        refresh_mhz: 60_000,
        scale_120: 180,
        x: 0,
        y: 0,
        transform: 0,
        enabled: true,
        ..OutputSummary::default()
    };
    server
        .state
        .reconfigure_output(primary_id, initial)
        .expect("set 2880x1800 @ 1.5x");

    let (mut locker, lock) = server.request_lock();
    locker.present_locked_frame(&mut server);
    let surface = locker.create_surface();
    let _frac = locker
        .events
        .fractional_scale_manager
        .as_ref()
        .expect("wp_fractional_scale_manager_v1")
        .get_fractional_scale(&surface, &locker.qh, ());
    let _lock_surface = locker.assign_lock(&lock, surface);
    locker.pump(&mut server);
    assert_eq!(
        locker.events.last_configure.map(|(_, w, h)| (w, h)),
        Some((1920, 1200))
    );
    assert_eq!(locker.events.last_preferred_scale, Some(180));

    let same_logical_1x = OutputSummary {
        name: "eDP-1".to_owned(),
        width: 1920,
        height: 1200,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 0,
        y: 0,
        transform: 0,
        enabled: true,
        ..OutputSummary::default()
    };
    server
        .state
        .reconfigure_output(primary_id, same_logical_1x)
        .expect("set 1920x1200 @ 1.0x");
    locker.pump(&mut server);
    assert_eq!(
        locker.events.last_preferred_scale,
        Some(120),
        "lock surface must receive updated wp_fractional_scale_v1::preferred_scale even when logical size stays 1920x1200"
    );

    lock.unlock_and_destroy();
    locker.pump(&mut server);
}

#[test]
fn kylver_shell_locker_uses_fractional_scale_on_mixed_outputs_and_resyncs_on_gpu_reset() {
    let shell_bin = resolve_or_build_shell_binary();
    let tmp = TempDir::new().expect("tempdir");
    let mut shell = ShellServer::new(
        tmp.path(),
        "kylver-locker-mixed-scale-e2e",
        (2880, 1800),
        false,
    );
    let primary_id = shell.server.state.primary_output().expect("primary").id;
    shell
        .server
        .state
        .reconfigure_output(
            primary_id,
            OutputSummary {
                name: "eDP-1".to_owned(),
                width: 2880,
                height: 1800,
                refresh_mhz: 60_000,
                scale_120: 180,
                x: 0,
                y: 0,
                transform: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("configure eDP-1 1.5x");
    let _hdmi_id = shell.server.state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1920,
        y: 0,
        transform: 0,
        enabled: true,
        ..OutputSummary::default()
    });

    let mut supervisor =
        LockerSupervisor::with_defaults(Some(shell_bin)).with_extra_args(["--no-watchers"]);
    shell.server.state.dispatch(Action::LockSession);
    let _ = shell.poll(&mut supervisor, Instant::now());
    shell.wait_for_secure_lock(
        &mut supervisor,
        "mixed-scale dual-output locker must become secure",
    );

    let read_scales = |state: &kylver_compositor::state::KylverState| {
        let mut list: Vec<_> = state
            .rune_surfaces
            .surfaces()
            .map(|r| ((r.logical_width, r.logical_height), r.render_scale_120()))
            .collect();
        list.sort();
        list
    };
    let expected_scales = vec![((1920, 1080), 120), ((1920, 1200), 180)];
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && read_scales(&shell.server.state) != expected_scales {
        shell
            .server
            .display
            .dispatch_clients(&mut shell.server.state)
            .expect("dispatch");
        shell.server.state.ack_headless_shell_frames();
        shell.server.display.flush_clients().expect("flush");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        read_scales(&shell.server.state),
        expected_scales,
        "locker must render eDP-1 at exact 1.5x (180/120, not integer 240/120) and HDMI-A-1 at 1.0x (120/120)"
    );

    // Reconfigure eDP-1 to 1920x1200 @ 1.0x (same logical size!) and verify locker repaints at 120.
    shell
        .server
        .state
        .reconfigure_output(
            primary_id,
            OutputSummary {
                name: "eDP-1".to_owned(),
                width: 1920,
                height: 1200,
                refresh_mhz: 60_000,
                scale_120: 120,
                x: 0,
                y: 0,
                transform: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("rescale eDP-1 to 1.0x");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        shell
            .server
            .display
            .dispatch_clients(&mut shell.server.state)
            .expect("dispatch");
        shell.server.state.ack_headless_shell_frames();
        shell.server.display.flush_clients().expect("flush");
        let edp_scale = shell
            .server
            .state
            .rune_surfaces
            .surfaces()
            .find(|r| (r.logical_width, r.logical_height) == (1920, 1200))
            .map(|r| r.render_scale_120());
        if edp_scale == Some(120) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let edp_scale = shell
        .server
        .state
        .rune_surfaces
        .surfaces()
        .find(|r| (r.logical_width, r.logical_height) == (1920, 1200))
        .map(|r| r.render_scale_120());
    assert_eq!(
        edp_scale,
        Some(120),
        "eDP-1 lock surface must rescale to 120/120"
    );

    // Capture frame seqs, trigger gpu_reset, and confirm both surfaces resend full glyph rows.
    let seqs_before: Vec<_> = {
        let mut v: Vec<_> = shell
            .server
            .state
            .rune_surfaces
            .surfaces()
            .map(|r| (r.id, r.last_frame_seq.unwrap_or(0)))
            .collect();
        v.sort_by_key(|(id, _)| *id);
        v
    };
    shell.server.state.track_renderer_buffers = true;
    shell.server.state.rune_surfaces.send_gpu_reset();
    shell
        .server
        .display
        .flush_clients()
        .expect("flush gpu_reset");
    let mut resynced: std::collections::BTreeMap<kylver_gpu::PanelId, (u32, u32)> =
        std::collections::BTreeMap::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && resynced.len() < seqs_before.len() {
        shell
            .server
            .display
            .dispatch_clients(&mut shell.server.state)
            .expect("dispatch");
        for rec in shell.server.state.rune_surfaces.surfaces() {
            if let Some(meta) = rec.pending_commit {
                let prev = seqs_before
                    .iter()
                    .find(|(id, _)| *id == rec.id)
                    .map_or(0, |(_, s)| *s);
                if meta.frame_seq > prev {
                    resynced.insert(rec.id, (meta.atlas_dirty_y_start, meta.atlas_dirty_y_end));
                }
            }
        }
        shell.server.state.ack_headless_shell_frames();
        shell.server.display.flush_clients().expect("flush");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(resynced.len(), seqs_before.len());
    for (id, (y0, y1)) in resynced {
        assert_eq!(y0, 0, "gpu_reset resync for {id} must start at atlas row 0");
        assert!(
            y1 > 0,
            "gpu_reset resync for {id} must upload non-empty glyph rows"
        );
    }

    supervisor.shutdown(Duration::from_secs(2));
    assert!(supervisor.child_pid().is_none());
}
