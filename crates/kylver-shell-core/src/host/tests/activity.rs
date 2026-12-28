// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::launcher::{AppBadge, DesktopApp, PinStore, build_kylver_menu_tree};
use kylver_services::{
    MprisPlayer, PipeWireNode, PipeWireSnapshot, TrayItem, TraySnapshot, TrayStatus,
};

#[test]
fn activity_snapshot_builds_from_pipewire_media_and_tray_and_deduplicates_syncs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::offline();
    let (mut host, records) = new_test_host_with_hub(
        hub.clone(),
        DisplayCutouts::empty(),
        tmp.path().join("stay-awake"),
    );

    // Initial connect push always sends once (even when empty).
    host.sync_activity_snapshot_if_changed(true);
    assert_eq!(
        records.lock().expect("lock").activity_snapshots.len(),
        1,
        "initial sync_activity_snapshot must be pushed on connect"
    );
    let initial: ActivitySnapshot =
        serde_json::from_str(&records.lock().expect("lock").activity_snapshots[0])
            .expect("valid JSON");
    assert_eq!(initial, ActivitySnapshot::default());

    // Redundant non-forced check with unchanged data emits nothing.
    host.sync_activity_snapshot_if_changed(false);
    assert_eq!(records.lock().expect("lock").activity_snapshots.len(), 1);

    // Populate PipeWire (running audio + running video + idle audio), MPRIS (Playing + Paused),
    // and SNI tray item.
    seed_pipewire(&hub);
    seed_players(&hub);
    seed_tray(&hub);
    hub.sync_service_snapshots();

    host.apply_service_snapshot(Arc::new(hub.snapshot()));
    assert_eq!(records.lock().expect("lock").activity_snapshots.len(), 2);
    check_activity(&records);
    // Re-applying same snapshot does not emit a duplicate message.
    host.apply_service_snapshot(Arc::new(hub.snapshot()));
    assert_eq!(records.lock().expect("lock").activity_snapshots.len(), 2);
}

fn seed_pipewire(hub: &ServiceHub) {
    hub.pipewire().set_snapshot(PipeWireSnapshot {
        available: true,
        nodes: vec![
            PipeWireNode {
                id: 1,
                name: "pw-audio".to_owned(),
                description: "Audio".to_owned(),
                media_class: "Stream/Output/Audio".to_owned(),
                app_name: Some("Firefox".to_owned()),
                sec_pid: Some(1111),
                state: "running".to_owned(),
                is_active_playback: true,
                is_active_audio_capture: false,
                is_active_video_stream: false,
                is_recording_mic: false,
            },
            PipeWireNode {
                id: 2,
                name: "pw-video".to_owned(),
                description: "Camera".to_owned(),
                media_class: "Stream/Input/Video".to_owned(),
                app_name: Some("OBS".to_owned()),
                sec_pid: Some(2222),
                state: "running".to_owned(),
                is_active_playback: false,
                is_active_audio_capture: false,
                is_active_video_stream: true,
                is_recording_mic: false,
            },
            PipeWireNode {
                id: 3,
                name: "pw-idle".to_owned(),
                description: "Idle".to_owned(),
                media_class: "Stream/Output/Audio".to_owned(),
                app_name: Some("IdleApp".to_owned()),
                sec_pid: Some(9999),
                state: "idle".to_owned(),
                is_active_playback: false,
                is_active_audio_capture: false,
                is_active_video_stream: false,
                is_recording_mic: false,
            },
        ],
        ..PipeWireSnapshot::default()
    });
}

fn seed_players(hub: &ServiceHub) {
    let _ = hub.media().set_players(
        vec![
            MprisPlayer {
                bus_name: "org.mpris.MediaPlayer2.spotify".to_owned(),
                key: "spotify".to_owned(),
                identity: "Spotify".to_owned(),
                desktop_entry: Some("com.spotify.Client".to_owned()),
                owner_pid: Some(3333),
                playback_status: PlaybackStatus::Playing,
                title: "Track".to_owned(),
                artist: "Artist".to_owned(),
                album: String::new(),
                art_url: None,
                track_id: None,
                length_us: None,
                position_us: None,
                position_updated_at_ms: None,
                can_play: true,
                can_pause: true,
                can_go_next: true,
                can_go_previous: true,
                can_seek: false,
                can_control: true,
                is_proxy: false,
                has_active_audio_stream: false,
            },
            MprisPlayer {
                bus_name: "org.mpris.MediaPlayer2.vlc".to_owned(),
                key: "vlc".to_owned(),
                identity: "VLC".to_owned(),
                desktop_entry: Some("vlc".to_owned()),
                owner_pid: Some(4444),
                playback_status: PlaybackStatus::Paused,
                title: "Paused".to_owned(),
                artist: String::new(),
                album: String::new(),
                art_url: None,
                track_id: None,
                length_us: None,
                position_us: None,
                position_updated_at_ms: None,
                can_play: true,
                can_pause: true,
                can_go_next: false,
                can_go_previous: false,
                can_seek: false,
                can_control: true,
                is_proxy: false,
                has_active_audio_stream: false,
            },
        ],
        true,
    );
}

fn seed_tray(hub: &ServiceHub) {
    hub.tray().set_snapshot(TraySnapshot {
        available: true,
        watcher_hosted: true,
        items: vec![TrayItem {
            service_key: ":1.55/StatusNotifierItem".to_owned(),
            bus_name: ":1.55".to_owned(),
            owner_pid: Some(5555),
            object_path: "/StatusNotifierItem".to_owned(),
            id: "discord".to_owned(),
            title: "Discord".to_owned(),
            status: TrayStatus::Active,
            icon_name: None,
            icon_theme_path: None,
            icon_path: None,
            is_symbolic: false,
            pixmap: None,
            tooltip_title: None,
            tooltip_description: None,
            item_is_menu: false,
            menu_path: None,
        }],
    });
}

fn check_activity(records: &Records) {
    let latest: ActivitySnapshot =
        serde_json::from_str(&records.lock().expect("lock").activity_snapshots[1])
            .expect("valid JSON");
    assert_eq!(latest.active_media_pids, vec![1111, 2222, 3333]);
    assert!(
        latest
            .active_media_app_names
            .contains(&"firefox".to_owned())
    );
    assert!(latest.active_media_app_names.contains(&"obs".to_owned()));
    assert!(
        latest
            .active_media_app_names
            .contains(&"com.spotify.client".to_owned())
    );
    assert!(
        latest
            .active_media_app_names
            .contains(&"spotify".to_owned())
    );
    assert!(!latest.active_media_app_names.contains(&"vlc".to_owned()));
    assert!(
        !latest
            .active_media_app_names
            .contains(&"idleapp".to_owned())
    );
    // Both Playing AND Paused MPRIS players + SNI tray owners are in dbus_service_pids.
    assert_eq!(latest.dbus_service_pids, vec![3333, 4444, 5555]);
}

#[test]
fn initial_activity_snapshot_waits_until_pipewire_media_and_tray_are_ready() {
    use kylver_services::{PipeWireSnapshot, TraySnapshot};

    let tmp = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::offline();
    let (mut host, records) = new_test_host_with_hub(
        hub.clone(),
        DisplayCutouts::empty(),
        tmp.path().join("stay-awake"),
    );

    // Verify real startup readiness calculation against `SliceRevisions::initial()` (revs = 1):
    // live session services must start `(false, false, false)` until discovery reports.
    let (pw_ready, media_ready, tray_ready) =
        initial_activity_service_readiness(true, &hub.snapshot(), SliceRevisions::initial());
    assert!(
        !pw_ready && !media_ready && !tray_ready,
        "initial SliceRevisions (1) must NOT mark live services ready before discovery"
    );
    // Offline / non-live hubs are immediately ready.
    assert_eq!(
        initial_activity_service_readiness(false, &hub.snapshot(), SliceRevisions::initial()),
        (true, true, true)
    );

    host.activity_pipewire_ready = pw_ready;
    host.activity_media_ready = media_ready;
    host.activity_tray_ready = tray_ready;

    // Initial connect must NOT push a premature empty snapshot before services report!
    host.sync_activity_snapshot_if_changed(true);
    assert!(
        records.lock().expect("lock").activity_snapshots.is_empty(),
        "must hold initial sync_activity_snapshot until PipeWire, Media, and Tray are ready"
    );

    // 1. PipeWire reports -> still waiting on Media and Tray.
    hub.pipewire().set_snapshot(PipeWireSnapshot {
        available: true,
        ..PipeWireSnapshot::default()
    });
    hub.sync_service_snapshots();
    host.apply_service_snapshot(Arc::new(hub.snapshot()));
    assert!(records.lock().expect("lock").activity_snapshots.is_empty());

    // 2. Media reports -> still waiting on Tray.
    let _ = hub.media().set_players(Vec::new(), true);
    hub.sync_service_snapshots();
    host.apply_service_snapshot(Arc::new(hub.snapshot()));
    assert!(records.lock().expect("lock").activity_snapshots.is_empty());

    // 3. Tray reports -> all three ready; initial ActivitySnapshot is pushed!
    hub.tray().set_snapshot(TraySnapshot {
        available: true,
        watcher_hosted: true,
        items: Vec::new(),
    });
    hub.sync_service_snapshots();
    host.apply_service_snapshot(Arc::new(hub.snapshot()));
    assert_eq!(
        records.lock().expect("lock").activity_snapshots.len(),
        1,
        "once PipeWire, Media, and Tray have all reported, initial ActivitySnapshot must push"
    );
}

#[test]
fn app_catalog_builds_from_launcher_deduplicates_syncs_and_dispatches_launch_desktop_app() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::offline();
    let (mut host, records) = new_test_host_with_hub(
        hub.clone(),
        DisplayCutouts::empty(),
        tmp.path().join("stay-awake"),
    );

    let (firefox, htop) = desktop_apps();
    let mut snap = (*host.latest_snapshot).clone();
    {
        let launcher = Arc::make_mut(&mut snap.launcher);
        launcher.apps = vec![firefox.clone(), htop.clone()];
        launcher.pins = PinStore::from_ids(vec!["apps.org.mozilla.firefox".to_owned()]);
        launcher.menu_tree = build_kylver_menu_tree::<&str>(&launcher.apps, &[]);
    }
    snap.slices.launcher = snap.slices.launcher.wrapping_add(1);
    snap.revision = snap.revision.wrapping_add(1);
    host.apply_service_snapshot(Arc::new(snap.clone()));
    check_catalog(&records);
    check_catalog_changes(&mut host, &records, &snap);
    check_command_builders();
    dispatch_launches(&mut host);
}

fn desktop_apps() -> (DesktopApp, DesktopApp) {
    let firefox = DesktopApp {
        id: "apps.org.mozilla.firefox".to_owned(),
        desktop_id: "org.mozilla.firefox".to_owned(),
        name: "Firefox".to_owned(),
        generic_name: "Web Browser".to_owned(),
        comment: "Browse the web".to_owned(),
        exec: "/usr/bin/firefox --new-window".to_owned(),
        raw_exec: "/usr/bin/firefox --new-window %u".to_owned(),
        icon_name: "firefox".to_owned(),
        icon_path: Some(PathBuf::from(
            "/usr/share/icons/hicolor/128x128/apps/firefox.png",
        )),
        keywords: vec!["internet".to_owned(), "browser".to_owned()],
        categories: vec!["Network".to_owned()],
        terminal: false,
        prefers_non_default_gpu: false,
        startup_wm_class: Some("firefox".to_owned()),
        badge: AppBadge::None,
        desktop_file: PathBuf::from("/usr/share/applications/org.mozilla.firefox.desktop"),
    };
    let htop = DesktopApp {
        id: "apps.htop".to_owned(),
        desktop_id: "htop".to_owned(),
        name: "htop".to_owned(),
        generic_name: "Process Viewer".to_owned(),
        comment: "Show System Processes".to_owned(),
        exec: "htop".to_owned(),
        raw_exec: "htop".to_owned(),
        icon_name: "htop".to_owned(),
        icon_path: None,
        keywords: vec!["system".to_owned(), "monitor".to_owned()],
        categories: vec!["System".to_owned()],
        terminal: true,
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge: AppBadge::Tui,
        desktop_file: PathBuf::from("/usr/share/applications/htop.desktop"),
    };

    (firefox, htop)
}

fn check_catalog(records: &Records) {
    // First launcher update pushes synced catalog over sync_app_catalog_fd.
    assert_eq!(records.lock().expect("lock").app_catalogs.len(), 1);
    let parsed: Vec<AppCatalogWireEntry> =
        serde_json::from_str(&records.lock().expect("lock").app_catalogs[0])
            .expect("valid catalog JSON");
    assert_eq!(parsed.len(), 2);
    // Sorted deterministically by desktop_id: htop then org.mozilla.firefox.
    assert_eq!(parsed[0].desktop_id, "htop");
    assert!(!parsed[0].pinned);
    assert_eq!(parsed[0].exec_basename, "htop");
    assert_eq!(parsed[0].exec_argv, vec!["htop"]);

    assert_eq!(parsed[1].desktop_id, "org.mozilla.firefox");
    assert_eq!(parsed[1].name, "Firefox");
    assert_eq!(parsed[1].generic_name, "Web Browser");
    assert_eq!(parsed[1].app_id, "firefox");
    assert_eq!(parsed[1].exec_basename, "firefox");
    assert_eq!(
        parsed[1].exec_argv,
        vec!["/usr/bin/firefox", "--new-window"]
    );
    assert_eq!(
        parsed[1].icon_path.as_deref(),
        Some("/usr/share/icons/hicolor/128x128/apps/firefox.png")
    );
    assert!(parsed[1].pinned);
}

fn check_catalog_changes(host: &mut TestHost, records: &Records, snap: &ShellSnapshot) {
    // Unchanged catalog on a subsequent Launcher slice bump is deduplicated (not resent).
    let mut same_snap = snap.clone();
    same_snap.slices.launcher = same_snap.slices.launcher.wrapping_add(1);
    host.apply_service_snapshot(Arc::new(same_snap));
    assert_eq!(
        records.lock().expect("lock").app_catalogs.len(),
        1,
        "unchanged app catalog must not be resent"
    );

    // Mutating pins changes catalog -> resent once.
    let mut updated_snap = snap.clone();
    Arc::make_mut(&mut updated_snap.launcher).pins = PinStore::from_ids(vec![
        "apps.org.mozilla.firefox".to_owned(),
        "apps.htop".to_owned(),
    ]);
    updated_snap.slices.launcher = updated_snap.slices.launcher.wrapping_add(2);
    updated_snap.revision = updated_snap.revision.wrapping_add(2);
    host.apply_service_snapshot(Arc::new(updated_snap));
    assert_eq!(records.lock().expect("lock").app_catalogs.len(), 2);
}

fn check_command_builders() {
    // Verify systemd-run --user --scope command builder and direct fallback builder.
    let scoped = build_scoped_desktop_app_command(
        "org.mozilla.firefox",
        AppCommand {
            program: "/usr/bin/firefox",
            args: &["--new-window".to_owned()],
            terminal: false,
            configured_terminal: None,
        },
        &Displays {
            wayland_display: Some("wayland-1".into()),
            xwayland_display: Some(":0".into()),
        },
        true,
    )
    .expect("build scoped command");
    assert_eq!(scoped.get_program(), "systemd-run");
    let scoped_args: Vec<String> = scoped
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(scoped_args.contains(&"--user".to_owned()));
    assert!(scoped_args.contains(&"--scope".to_owned()));
    assert!(
        scoped_args
            .iter()
            .any(|a| a.starts_with("--unit=app-kylver-org.mozilla.firefox-")
                && a.ends_with(".scope"))
    );
    assert!(scoped_args.ends_with(&[
        "--".to_owned(),
        "/usr/bin/firefox".to_owned(),
        "--new-window".to_owned()
    ]));

    let direct = build_scoped_desktop_app_command(
        "org.mozilla.firefox",
        AppCommand {
            program: "/usr/bin/firefox",
            args: &["--new-window".to_owned()],
            terminal: false,
            configured_terminal: None,
        },
        &Displays {
            wayland_display: Some("wayland-1".into()),
            xwayland_display: None,
        },
        false,
    )
    .expect("build direct fallback command");
    assert_eq!(direct.get_program(), "/usr/bin/firefox");
}

fn dispatch_launches(host: &mut TestHost) {
    // WaylandEvent::LaunchDesktopApp resolves and dispatches the matching desktop app cleanly.
    let launched = Arc::new(Mutex::new(Vec::new()));
    host.launched_desktop_apps = Some(Arc::clone(&launched));
    host.wayland.push_event(WaylandEvent::LaunchDesktopApp {
        request_id: None,
        desktop_id: "org.mozilla.firefox".to_owned(),
        target_workspace: 3,
    });
    host.wayland.push_event(WaylandEvent::LaunchDesktopApp {
        request_id: None,
        desktop_id: "htop".to_owned(),
        target_workspace: 2,
    });
    host.wayland.push_event(WaylandEvent::LaunchDesktopApp {
        request_id: None,
        desktop_id: "nonexistent.app".to_owned(),
        target_workspace: 1,
    });
    host.process_wayland_events();

    let launched_guard = launched.lock().expect("lock");
    assert_eq!(launched_guard.len(), 2);
    assert_eq!(
        launched_guard[0],
        (
            "org.mozilla.firefox".to_owned(),
            3,
            "/usr/bin/firefox".to_owned(),
            vec!["--new-window".to_owned()],
            false,
        )
    );
    assert_eq!(
        launched_guard[1],
        ("htop".to_owned(), 2, "htop".to_owned(), Vec::new(), true)
    );
}
