// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn slice_revisions_covers_all_slice2_domains() {
    assert_eq!(ServiceSlice::ALL.len(), 21);
    let initial = SliceRevisions::initial();
    for slice in ServiceSlice::ALL {
        assert_eq!(initial.get(slice), 1);
    }
    let mut next = initial;
    for slice in [
        ServiceSlice::Tray,
        ServiceSlice::Media,
        ServiceSlice::Network,
        ServiceSlice::Power,
        ServiceSlice::PipeWire,
        ServiceSlice::Idle,
        ServiceSlice::Fcitx5,
        ServiceSlice::Bluetooth,
        ServiceSlice::Clipboard,
        ServiceSlice::Notifications,
        ServiceSlice::Capture,
        ServiceSlice::Monitors,
        ServiceSlice::Monitor,
        ServiceSlice::Polkit,
        ServiceSlice::PortalPicker,
        ServiceSlice::Updates,
    ] {
        next.bump(slice);
        assert_eq!(next.get(slice), 2);
    }
    assert_eq!(next.changed_slices(&initial).len(), 16);
    assert!(!next.any_changed(
        &initial,
        &[
            ServiceSlice::Compositor,
            ServiceSlice::Theme,
            ServiceSlice::Clock,
            ServiceSlice::Config,
            ServiceSlice::Launcher,
        ]
    ));
}

#[test]
fn service_hub_offline_isolates_slice2_services_and_fires_selective_wakeups() {
    let hub = ServiceHub::offline();
    let snap = hub.snapshot();
    assert_offline_services(&snap);
    assert_offline_prompts(&snap);
    assert_offline_handles(&hub);
    assert_offline_integrations(&hub);

    let notif_hits = count_wakeups(&hub, &[ServiceSlice::Notifications]);
    let clip_hits = count_wakeups(&hub, &[ServiceSlice::Clipboard]);
    let comp_hits = count_wakeups(&hub, &[ServiceSlice::Compositor]);
    let polkit_hits = count_wakeups(&hub, &[ServiceSlice::Polkit]);
    let picker_hits = count_wakeups(&hub, &[ServiceSlice::PortalPicker]);

    check_notifications(&hub, &notif_hits, &clip_hits, &comp_hits);
    check_clipboard(&hub, &clip_hits, &notif_hits, &comp_hits);

    // Enqueuing a Polkit prompt wakes ONLY Polkit subscribers.
    let _polkit_rx = hub.polkit().enqueue_test_prompt(
        "hub-cookie-1",
        "org.freedesktop.policykit.exec",
        "Authenticate",
        "security-high",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );
    assert_eq!(polkit_hits.load(Ordering::Acquire), 1);
    assert_eq!(picker_hits.load(Ordering::Acquire), 0);
    assert_eq!(
        hub.snapshot()
            .polkit
            .active
            .as_ref()
            .map(|p| p.cookie.as_str()),
        Some("hub-cookie-1")
    );
    let cancelled = hub.polkit().cancel("hub-cookie-1");
    assert!(cancelled);
    assert_eq!(polkit_hits.load(Ordering::Acquire), 2);
    assert!(hub.snapshot().polkit.active.is_none());

    check_picker_shutdown(&hub, &picker_hits, &polkit_hits);
}

fn assert_offline_services(snap: &ShellSnapshot) {
    assert!(snap.tray.items.is_empty());
    assert!(snap.media.players.is_empty());
    check_device_services(&snap.network, &snap.power, &snap.pipewire);
    assert!(!snap.idle.stay_awake);
    assert!(!snap.fcitx5.available);
    assert!(!snap.bluetooth.available);
}

fn check_device_services(
    network: &NetworkSnapshot,
    power: &PowerSnapshot,
    audio: &PipeWireSnapshot,
) {
    assert!(!network.available);
    assert!(!power.available);
    assert!(!audio.available);
}

fn assert_offline_prompts(snap: &ShellSnapshot) {
    assert!(snap.clipboard.is_empty());
    assert!(snap.notifications.active_toasts.is_empty());
    let polkit = &snap.polkit;
    assert!(!polkit.registered);
    assert!(polkit.active.is_none());
    let picker = &snap.portal_picker;
    assert!(picker.active.is_none());
    assert_eq!(picker.queue_len, 0);
}

fn assert_offline_handles(hub: &ServiceHub) {
    // Accessors return valid offline service handles.
    assert!(hub.tray().snapshot().items.is_empty());
    assert!(hub.media().snapshot().players.is_empty());
    check_device_services(
        &hub.network().snapshot(),
        &hub.power().snapshot(),
        &hub.pipewire().snapshot(),
    );
    assert!(!hub.bluetooth().snapshot().available);
}

fn assert_offline_integrations(hub: &ServiceHub) {
    assert!(!hub.fcitx5().snapshot().available);
    assert!(!hub.idle().snapshot().stay_awake);
    assert!(!hub.polkit().snapshot().registered);
    let picker = hub.portal_picker().snapshot();
    assert!(picker.active.is_none());
    assert_eq!(hub.thumbnails().cache_dir(), Path::new(""));
}

fn check_wakeups(counters: [&AtomicUsize; 3], expected: [usize; 3]) {
    for (counter, count) in counters.into_iter().zip(expected) {
        assert_eq!(counter.load(Ordering::Acquire), count);
    }
}

fn check_notifications(
    hub: &ServiceHub,
    notif_hits: &AtomicUsize,
    clip_hits: &AtomicUsize,
    comp_hits: &AtomicUsize,
) {
    // Ingesting a notification updates ShellSnapshot::notifications and wakes ONLY
    // Notifications subscribers.
    let outcome = hub.notifications().ingest(IncomingNotification {
        app_name: "KylverTest".to_owned(),
        summary: "Build finished".to_owned(),
        body: "All targets green".to_owned(),
        ..IncomingNotification::default()
    });
    assert!(outcome.id > 0);
    check_wakeups([notif_hits, clip_hits, comp_hits], [1, 0, 0]);
    assert_eq!(hub.snapshot().notifications.active_toasts.len(), 1);
    assert_eq!(
        hub.snapshot().notifications.active_toasts[0].record.summary,
        "Build finished"
    );

    // Toggling DND updates ShellSnapshot::notifications again.
    let changed = hub.notifications().set_dnd(true);
    assert!(changed);
    assert!(hub.snapshot().notifications.dnd);
    assert_eq!(notif_hits.load(Ordering::Acquire), 2);
}

fn check_clipboard(
    hub: &ServiceHub,
    clip_hits: &AtomicUsize,
    notif_hits: &AtomicUsize,
    comp_hits: &AtomicUsize,
) {
    // Recording a clipboard text entry wakes ONLY Clipboard subscribers.
    let entry = hub
        .clipboard()
        .record_text("hello kylver", &["text/plain"])
        .expect("record clipboard text");
    assert!(entry.is_some());
    check_wakeups([clip_hits, notif_hits, comp_hits], [1, 2, 0]);
    assert_eq!(hub.snapshot().clipboard.len(), 1);
    assert_eq!(
        hub.snapshot().clipboard[0].text.as_deref(),
        Some("hello kylver")
    );
}

fn check_picker_shutdown(hub: &ServiceHub, picker_hits: &AtomicUsize, polkit_hits: &AtomicUsize) {
    // Enqueuing a PortalPicker request wakes ONLY PortalPicker subscribers.
    let mut picker_rx = hub
        .portal_picker()
        .enqueue_test_request(PortalPickerRequest {
            request_id: "hub-pick-1".to_owned(),
            app_id: "org.mozilla.firefox".to_owned(),
            mode: crate::portal_picker::PortalPickerMode::ScreenCast,
            allow_monitors: true,
            allow_windows: true,
            multiple: false,
            allow_persist: false,
            cursor_mode: 1,
            wallpaper: None,
            shortcuts: None,
            remote_desktop: None,
            input_capture: None,
            candidates: vec![PortalCandidate {
                id: "DP-1".to_owned(),
                kind: PortalSourceKind::Monitor,
                title: "DP-1".to_owned(),
                subtitle: "2560x1440".to_owned(),
                app_id: None,
                width: 2560,
                height: 1440,
                thumbnail_path: None,
                icon_name: None,
                icon_path: None,
            }],
        });
    assert_eq!(picker_hits.load(Ordering::Acquire), 1);
    assert_eq!(polkit_hits.load(Ordering::Acquire), 2);
    assert_eq!(hub.snapshot().portal_picker.queue_len, 1);

    // Stopping the hub cancels pending portal picker requests cleanly.
    hub.stop();
    assert!(matches!(
        picker_rx.try_recv().expect("picker stop reply"),
        Err(PortalPickerDbusError::Cancelled(_))
    ));
}

#[test]
fn service_hub_in_dir_isolates_slice2_persistence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::with_paths(ServicePaths::in_dir(dir.path()));

    let entry = hub
        .clipboard()
        .record_text("persisted snippet", &["text/plain"])
        .expect("record persisted snippet");
    assert!(entry.is_some());
    assert!(dir.path().join("state/clipboard-history.json").is_file());

    let _ = hub.notifications().set_dnd(true);
    hub.notifications()
        .flush_persistence()
        .expect("flush notifications");
    assert!(dir.path().join("state/notifications-state.json").is_file());

    hub.stop();
}

#[test]
fn service_hub_drop_flushes_dirty_notification_persistence_without_explicit_stop() {
    let dir = tempfile::tempdir().expect("tempdir");
    {
        let hub = ServiceHub::with_paths(ServicePaths::in_dir(dir.path()));
        assert!(hub.notifications().set_dnd(true));
        let outcome = hub.notifications().ingest(IncomingNotification {
            app_name: "DropTest".to_owned(),
            summary: "Flush on drop".to_owned(),
            body: "Should persist automatically".to_owned(),
            ..IncomingNotification::default()
        });
        assert!(outcome.id > 0);
        // Intentionally drop `hub` without calling `hub.stop()` or `flush_persistence()`.
    }

    let state_path = dir.path().join("state/notifications-state.json");
    let history_path = dir.path().join("state/notifications-history.json");
    assert!(
        state_path.is_file(),
        "dropping ServiceHub must flush dirty notifications-state.json"
    );
    assert!(
        history_path.is_file(),
        "dropping ServiceHub must flush dirty notifications-history.json"
    );
    let state_raw = fs::read_to_string(&state_path).expect("read state json");
    assert!(state_raw.contains("\"dnd\": true"));
}
