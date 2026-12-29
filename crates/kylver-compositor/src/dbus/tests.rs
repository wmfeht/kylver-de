// SPDX-License-Identifier: MIT

use std::{
    path::Path,
    time::{Duration, Instant},
};
mod packaging;
use kylver_tokens::{Rgba, ThemeOverride, kylver_dark, kylver_light, tokyo_night};
use zbus::object_server::Interface;

use super::*;

fn assert_accent(portal: &PortalSettings, tokens: &SemanticTokens) {
    let (r, g, b) = portal.accent_color();
    assert!((r - f64::from(tokens.surface.accent.r)).abs() < 1e-6);
    assert!((g - f64::from(tokens.surface.accent.g)).abs() < 1e-6);
    assert!((b - f64::from(tokens.surface.accent.b)).abs() < 1e-6);
}

#[test]
fn portal_settings_from_tokens_maps_dark_light_contrast_and_accent_rgb() {
    let dark = kylver_dark();
    let dark_portal = portal_settings_from_tokens(&dark);
    assert_eq!(dark_portal.color_scheme(), COLOR_SCHEME_PREFER_DARK);
    assert_eq!(dark_portal.contrast(), CONTRAST_NO_PREFERENCE);
    assert_accent(&dark_portal, &dark);
    assert_eq!(
        dark_portal.as_dbus_tuple(),
        (
            COLOR_SCHEME_PREFER_DARK,
            dark_portal.accent_color(),
            CONTRAST_NO_PREFERENCE
        )
    );

    let light = kylver_light();
    let light_portal = portal_settings_from_tokens(&light);
    assert_eq!(light_portal.color_scheme(), COLOR_SCHEME_PREFER_LIGHT);
    assert_eq!(light_portal.contrast(), CONTRAST_NO_PREFERENCE);
    assert_accent(&light_portal, &light);

    // Explicit high-contrast theme presets set contrast = 1; standard presets stay 0.
    for hc_name in [
        "high-contrast",
        "kylver-high-contrast",
        "High Contrast Dark",
        "kylver_high_contrast",
        "highcontrast-light",
        "kylver-hc",
        "hc",
    ] {
        let mut hc_tokens = kylver_dark();
        hc_tokens.name = hc_name.to_owned();
        let hc_portal = portal_settings_from_tokens(&hc_tokens);
        assert_eq!(
            hc_portal.contrast(),
            CONTRAST_HIGHER,
            "expected contrast = 1 for high-contrast preset `{hc_name}`"
        );
    }
    for standard_name in ["kylver-dark", "tokyo-night", "nord", "custom-sketch"] {
        let mut std_tokens = kylver_dark();
        std_tokens.name = standard_name.to_owned();
        let std_portal = portal_settings_from_tokens(&std_tokens);
        assert_eq!(
            std_portal.contrast(),
            CONTRAST_NO_PREFERENCE,
            "expected contrast = 0 for standard preset `{standard_name}`"
        );
    }

    // Non-finite and out-of-range accent channels clamp safely into [0.0, 1.0].
    let mut clamped_tokens = kylver_dark();
    clamped_tokens.surface.accent = Rgba {
        r: 1.8,
        g: -0.4,
        b: f32::NAN,
        a: 1.0,
    };
    let clamped_portal = portal_settings_from_tokens(&clamped_tokens);
    assert_eq!(clamped_portal.accent_color(), (1.0, 0.0, 0.0));
}

#[test]
fn portal_settings_diff_reports_only_changed_keys() {
    let dark_portal = portal_settings_from_tokens(&kylver_dark());
    assert!(dark_portal.diff(&dark_portal).is_empty());

    let tokyo_portal = portal_settings_from_tokens(&tokyo_night());
    let accent_only = dark_portal.diff(&tokyo_portal);
    assert_eq!(accent_only.len(), 1);
    assert_eq!(accent_only[0].namespace, APPEARANCE_NAMESPACE);
    assert_eq!(accent_only[0].key, ACCENT_COLOR_KEY);

    let light_portal = portal_settings_from_tokens(&kylver_light());
    let scheme_and_accent = dark_portal.diff(&light_portal);
    assert!(
        scheme_and_accent
            .iter()
            .any(|c| c.key == COLOR_SCHEME_KEY && c.value == PortalSettingValue::U32(2))
    );
    assert!(scheme_and_accent.iter().any(|c| c.key == ACCENT_COLOR_KEY));

    let mut hc_dark = kylver_dark();
    hc_dark.name = "kylver-high-contrast".to_owned();
    let hc_portal = portal_settings_from_tokens(&hc_dark);
    let contrast_only = dark_portal.diff(&hc_portal);
    assert_eq!(
        contrast_only,
        vec![PortalSettingChange {
            namespace: APPEARANCE_NAMESPACE,
            key: CONTRAST_KEY,
            value: PortalSettingValue::U32(CONTRAST_HIGHER),
        }]
    );
}

#[test]
fn dbus_bridge_degrades_gracefully_offline_when_bus_absent_or_nonexistent() {
    let dark = kylver_dark();
    let snap = CompositorSnapshot {
        wayland_display: "wayland-test".to_owned(),
        outputs: vec![kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            focused: true,
            active_workspace: 2,
            active_layout: "kylver.master".to_owned(),
            ..kylver_protocol::ipc::OutputSummary::default()
        }],
        ..CompositorSnapshot::default()
    };

    // 1. Absent address -> immediate offline no-op, zero runtime spawned.
    let offline = DbusBridge::try_start_with_address(None, snap.clone(), &dark, 1, 1, None);
    assert!(offline.is_startup_settled());
    assert!(!offline.is_connected());
    assert!(offline.drain_commands().is_empty());
    offline.update_snapshot(snap.clone());
    offline.update_theme(&kylver_light());
    drop(offline);

    // 2. Nonexistent socket path -> settles cleanly offline without blocking or panicking.
    let bogus_addr = "unix:path=/tmp/kylver-nonexistent-dbus-test-socket-999999/bus";
    let start = Instant::now();
    let bridge = DbusBridge::try_start_with_address(Some(bogus_addr), snap, &dark, 1, 1, None);
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "DbusBridge::try_start_with_address must never block startup"
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    while !bridge.is_startup_settled() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        bridge.is_startup_settled(),
        "unreachable bus must settle promptly"
    );
    assert!(!bridge.is_connected());
    assert!(bridge.drain_commands().is_empty());

    let drop_start = Instant::now();
    drop(bridge);
    assert!(
        drop_start.elapsed() < Duration::from_millis(250),
        "DbusBridge::drop must be non-blocking"
    );
}

#[test]
fn compositor_dbus_interface_reads_status_appearance_and_queues_all_commands() {
    use std::sync::atomic::AtomicUsize;

    let initial = CompositorSnapshot {
        wayland_display: "wayland-dbus-test".to_owned(),
        outputs: vec![kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            focused: true,
            active_workspace: 3,
            active_layout: "kylver.dwindle".to_owned(),
            ..kylver_protocol::ipc::OutputSummary::default()
        }],
        theme_name: "tokyo-night".to_owned(),
        ..CompositorSnapshot::default()
    };
    let initial_appearance = portal_settings_from_tokens(&tokyo_night());
    let snapshot = Arc::new(RwLock::new(initial.clone()));
    let portal_settings = Arc::new(RwLock::new(initial_appearance.clone()));
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&wakes);

    let iface = CompositorDbusInterface {
        snapshot,
        portal_settings,
        cmd_tx,
        waker: Some(Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::Relaxed);
        })),
    };

    let status_json = iface.get_status_json();
    let parsed: CompositorSnapshot =
        serde_json::from_str(&status_json).expect("GetStatusJson must return valid JSON");
    assert_eq!(parsed, initial);

    assert_eq!(
        iface.get_appearance_settings(),
        initial_appearance.as_dbus_tuple()
    );

    assert_interface_exports(&iface);
    iface.switch_workspace(4);
    iface.cycle_layout();
    iface.set_layout("scroll".to_owned());
    iface.toggle_launcher("apps".to_owned());
    iface.reload_theme();

    let received: Vec<DbusCommand> = cmd_rx.try_iter().collect();
    assert_eq!(
        received,
        vec![
            DbusCommand::SwitchWorkspace(4),
            DbusCommand::CycleLayout,
            DbusCommand::SetLayout("scroll".to_owned()),
            DbusCommand::ToggleLauncher("apps".to_owned()),
            DbusCommand::ReloadTheme,
        ]
    );
    assert_eq!(wakes.load(Ordering::Relaxed), 5);
}

fn assert_interface_exports(iface: &CompositorDbusInterface) {
    // Introspect org.kylver.Compositor to verify GetAppearanceSettings + AppearanceChanged
    // are exported and org.freedesktop.portal.Settings is NOT exported.
    let mut introspection = String::new();
    iface.introspect_to_writer(&mut introspection, 0);
    assert_eq!(CompositorDbusInterface::name(), COMPOSITOR_INTERFACE_NAME);
    assert_appearance_api(&introspection);
    assert!(
        !introspection.contains("org.freedesktop.portal.Settings"),
        "org.kylver.Compositor must never export frontend org.freedesktop.portal.Settings"
    );
}

fn assert_appearance_api(introspection: &str) {
    assert!(
        introspection.contains("GetAppearanceSettings"),
        "org.kylver.Compositor must expose GetAppearanceSettings: {introspection}"
    );
    assert!(
        introspection.contains("AppearanceChanged"),
        "org.kylver.Compositor must expose AppearanceChanged signal: {introspection}"
    );
}

#[test]
fn dbus_bridge_poll_applies_commands_and_syncs_state_and_theme_revisions() {
    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-dbus-poll-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
        kylver_tokens::ThemeStore::load_from_paths(None, None),
    )
    .expect("init KylverState");

    let mut bridge = DbusBridge::try_start_with_address(
        None,
        state.compositor_snapshot(),
        &state.theme_store.snapshot().tokens,
        state.state_revision,
        state.theme_store.revision(),
        None,
    );

    exercise_workspace_commands(&mut state);
    // Attach an in-memory theme channel to verify AppearanceChanged emission gating.
    let (theme_tx, mut theme_rx) = tokio_mpsc::unbounded_channel();
    bridge.theme_tx = Some(theme_tx);

    // Theme switch + bridge poll syncs both cached CompositorSnapshot and PortalSettings,
    // and queues an AppearanceChanged notification because color-scheme & accent changed.
    let _ = state
        .set_theme_preset("kylver-light")
        .expect("set light theme");
    let _ = bridge.poll(&mut state);

    let cached_snap = bridge
        .snapshot
        .read()
        .expect("read cached snapshot")
        .clone();
    assert_eq!(
        cached_snap
            .outputs
            .iter()
            .find(|o| o.focused)
            .map(|o| o.active_workspace),
        Some(4)
    );
    assert_eq!(cached_snap.theme_name, "kylver-light");

    let cached_portal = bridge
        .portal_settings
        .read()
        .expect("read cached portal settings")
        .clone();
    assert_eq!(cached_portal.color_scheme(), COLOR_SCHEME_PREFER_LIGHT);
    let queued_light = theme_rx
        .try_recv()
        .expect("theme preset change must queue AppearanceChanged update");
    assert_eq!(queued_light, cached_portal);

    // Non-appearance token revision bump (roundness only) must NOT queue AppearanceChanged.
    let _ = state.theme_store.apply_override(&ThemeOverride {
        roundness: Some(1.5),
        ..ThemeOverride::default()
    });
    let _ = bridge.poll(&mut state);
    assert!(
        theme_rx.try_recv().is_err(),
        "non-appearance theme revision must not emit spurious AppearanceChanged"
    );

    // High-contrast theme switch queues AppearanceChanged with contrast = 1.
    let mut hc_tokens = kylver_light();
    hc_tokens.name = "kylver-high-contrast".to_owned();
    let _ = state.theme_store.replace(hc_tokens);
    let _ = bridge.poll(&mut state);
    let queued_hc = theme_rx
        .try_recv()
        .expect("contrast change must queue AppearanceChanged update");
    assert_eq!(queued_hc.contrast(), CONTRAST_HIGHER);
}

fn exercise_workspace_commands(state: &mut KylverState) {
    // Apply commands through apply_dbus_command and verify state updates.
    apply_dbus_command(state, DbusCommand::SwitchWorkspace(4));
    assert_eq!(state.core.active_workspace(), 4);

    let before_layout = state.core.active_layout_id().to_owned();
    apply_dbus_command(state, DbusCommand::CycleLayout);
    if state.core.available_layouts().len() > 1 {
        assert_ne!(state.core.active_layout_id(), before_layout);
    }

    apply_dbus_command(state, DbusCommand::SetLayout(before_layout.clone()));
    assert_eq!(state.core.active_layout_id(), before_layout);

    // ToggleLauncher with no connected shell is a safe no-op.
    apply_dbus_command(state, DbusCommand::ToggleLauncher(String::new()));
}

#[test]
fn systemd_user_units_and_wayland_session_desktop_entry_are_valid() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("resolve workspace root");
    packaging::session_target(&repo_root);
    packaging::compositor_service(&repo_root);
    packaging::shell_service(&repo_root);
    packaging::desktop_entry(&repo_root);
    packaging::activation_services(&repo_root);
    packaging::portal_interfaces(&repo_root);
    packaging::portal_preferences(&repo_root);
    packaging::portal_activation(&repo_root);
    packaging::portal_service(&repo_root);
    packaging::nvidia_application_profile(&repo_root);
}

#[test]
fn dbus_bridge_redacts_status_and_blocks_commands_when_session_locked() {
    use kylver_core::{Action, Size};
    use smithay::reexports::wayland_server::Display;

    use crate::state::KylverState;

    let display = Display::<KylverState>::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "test-dbus-lock".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    let win_id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win_id });
    state.dispatch(Action::WindowMetadataChanged {
        id: win_id,
        app_id: "org.kylver.SecretNotes".to_owned(),
        title: "Top Secret Passwords".to_owned(),
    });
    assert_eq!(state.core.active_workspace(), 1);
    let initial_layout = state.core.active_layout_id().to_owned();

    // Start offline D-Bus bridge and verify unlocked snapshot exposes live windows.
    let mut bridge = DbusBridge::try_start_with_address(
        None,
        state.public_compositor_snapshot(),
        &state.theme_store.snapshot().tokens,
        state.state_revision,
        state.theme_store.revision(),
        None,
    );
    assert_visible_window(&bridge, win_id.0);

    // Lock session and poll bridge -> cached GetStatusJson snapshot MUST redact windows,
    // focused_window_id, and overview while marking `locked = true`.
    state.dispatch(Action::LockSession);
    state.dispatch(Action::SessionLockConfirmed);
    let _ = bridge.poll(&mut state);
    assert_locked_snapshot(&bridge);

    // All mutating D-Bus commands MUST be silently ignored while locked.
    apply_dbus_command(&mut state, DbusCommand::SwitchWorkspace(3));
    apply_dbus_command(&mut state, DbusCommand::CycleLayout);
    apply_dbus_command(&mut state, DbusCommand::SetLayout("floating".to_owned()));
    apply_dbus_command(&mut state, DbusCommand::ToggleLauncher("apps".to_owned()));
    apply_dbus_command(&mut state, DbusCommand::ReloadTheme);
    assert_eq!(
        state.core.active_workspace(),
        1,
        "D-Bus SwitchWorkspace must be blocked while locked"
    );
    assert_eq!(
        state.core.active_layout_id(),
        initial_layout,
        "D-Bus CycleLayout/SetLayout must be blocked while locked"
    );

    // Unlock -> poll restores live window snapshot and re-enables D-Bus commands.
    state.dispatch(Action::SessionUnlocked);
    let _ = bridge.poll(&mut state);
    assert_visible_window(&bridge, win_id.0);
    apply_dbus_command(&mut state, DbusCommand::SwitchWorkspace(2));
    assert_eq!(state.core.active_workspace(), 2);
}

fn assert_visible_window(bridge: &DbusBridge, id: u64) {
    let snap = bridge
        .snapshot
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(!snap.locked);
    assert_eq!(snap.windows.len(), 1);
    assert_eq!(snap.focused_window_id, Some(id));
}

fn assert_locked_snapshot(bridge: &DbusBridge) {
    let snap = bridge
        .snapshot
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(snap.locked, "D-Bus snapshot must report locked = true");
    assert_redacted(&snap);
}

fn assert_redacted(snap: &CompositorSnapshot) {
    assert!(
        snap.windows.is_empty(),
        "D-Bus GetStatusJson must redact all window titles/app_ids while locked"
    );
    assert_eq!(
        snap.focused_window_id, None,
        "D-Bus GetStatusJson must redact focused_window_id while locked"
    );
    assert_eq!(
        snap.overview, None,
        "D-Bus GetStatusJson must redact overview while locked"
    );
}

#[test]
fn untrusted_dbus_unlock_is_rejected_and_lock_sleep_commands_work_safely() {
    use std::sync::atomic::AtomicUsize;

    use kylver_core::{Action, DpmsMode, SessionLockPhase, Size};
    use smithay::reexports::wayland_server::Display;

    let display = Display::<KylverState>::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "test-dbus-lock-cmd".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    // CompositorDbusInterface::lock_session queues LockSession and invokes wake callback.
    let snapshot = Arc::new(RwLock::new(state.public_compositor_snapshot()));
    let portal_settings = Arc::new(RwLock::new(portal_settings_from_tokens(
        &state.theme_store.snapshot().tokens,
    )));
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&wakes);
    let iface = CompositorDbusInterface {
        snapshot,
        portal_settings,
        cmd_tx,
        waker: Some(Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::Relaxed);
        })),
    };
    iface.lock_session();
    assert_eq!(cmd_rx.try_recv().ok(), Some(DbusCommand::LockSession));
    assert_eq!(wakes.load(Ordering::Relaxed), 1);

    // Unlocked -> LockSession transitions to Locking.
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
    apply_dbus_command(&mut state, DbusCommand::LockSession);
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);

    // Security invariant: untrusted session-bus UnlockSession MUST NEVER unlock the session.
    apply_dbus_command(&mut state, DbusCommand::UnlockSession);
    assert!(
        state.core.is_locked(),
        "untrusted apply_dbus_command(UnlockSession) must never bypass session lock"
    );
    state.dispatch(Action::SessionLockConfirmed);
    apply_dbus_command(&mut state, DbusCommand::UnlockSession);
    assert_eq!(
        state.core.session_lock_phase(),
        SessionLockPhase::Locked,
        "untrusted apply_dbus_command(UnlockSession) must remain locked when Locked"
    );

    // SystemResume is ignored via untrusted session D-Bus while locked.
    state.dispatch(Action::SetDpms(DpmsMode::Off));
    assert!(!state.core.is_dpms_on());
    apply_dbus_command(&mut state, DbusCommand::SystemResume);
    assert!(!state.core.is_dpms_on());

    // Once unlocked, SystemResume wakes DPMS and PrepareForSleep triggers LockSession.
    state.dispatch(Action::SessionUnlocked);
    apply_dbus_command(&mut state, DbusCommand::SystemResume);
    assert!(state.core.is_dpms_on());
    apply_dbus_command(&mut state, DbusCommand::PrepareForSleep);
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);
}

#[test]
fn compositor_name_request_flags_gate_replace_existing() {
    let nested = compositor_name_request_flags(false);
    assert!(nested.contains(RequestNameFlags::AllowReplacement));
    assert!(nested.contains(RequestNameFlags::DoNotQueue));
    assert!(!nested.contains(RequestNameFlags::ReplaceExisting));

    let session = compositor_name_request_flags(true);
    assert!(session.contains(RequestNameFlags::AllowReplacement));
    assert!(session.contains(RequestNameFlags::DoNotQueue));
    assert!(session.contains(RequestNameFlags::ReplaceExisting));
}
