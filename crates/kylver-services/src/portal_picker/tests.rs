// SPDX-License-Identifier: MIT

use super::*;

fn sample_candidate(id: &str, kind: PortalSourceKind, title: &str) -> PortalCandidate {
    PortalCandidate {
        id: id.to_owned(),
        kind,
        title: title.to_owned(),
        subtitle: "2560x1440".to_owned(),
        app_id: (kind == PortalSourceKind::Window).then(|| "org.example.App".to_owned()),
        width: 2560,
        height: 1440,
        thumbnail_path: None,
        icon_name: None,
        icon_path: None,
    }
}

fn sample_request(id: &str, multiple: bool, allow_persist: bool) -> PortalPickerRequest {
    PortalPickerRequest {
        request_id: id.to_owned(),
        app_id: "org.mozilla.firefox".to_owned(),
        mode: PortalPickerMode::ScreenCast,
        allow_monitors: true,
        allow_windows: true,
        multiple,
        allow_persist,
        cursor_mode: 2,
        candidates: vec![
            sample_candidate("DP-1", PortalSourceKind::Monitor, "DP-1"),
            sample_candidate("eDP-1", PortalSourceKind::Monitor, "eDP-1"),
            sample_candidate("win-42", PortalSourceKind::Window, "Terminal"),
        ],
        wallpaper: None,
        shortcuts: None,
        remote_desktop: None,
        input_capture: None,
    }
}

fn assert_empty(svc: &PortalPickerService) {
    assert!(svc.snapshot().active.is_none());
    assert_eq!(svc.snapshot().queue_len, 0);
}

fn assert_cancelled((accepted, ids, persist): (bool, String, bool)) {
    assert!(!accepted);
    assert_eq!(ids, "[]");
    assert!(!persist);
}

#[test]
fn queues_requests_in_fifo_order_and_confirms_single_and_multi_select() {
    let svc = PortalPickerService::offline();
    assert_empty(&svc);

    let mut rx1 = svc.enqueue_test_request(sample_request("req-1", false, false));
    let mut rx2 = svc.enqueue_test_request(sample_request("req-2", true, true));

    let snap = svc.snapshot();
    assert_eq!(snap.queue_len, 2);
    assert_eq!(
        snap.active.as_ref().map(|r| r.request_id.as_str()),
        Some("req-1")
    );

    assert_invalid_selections_rejected(&svc);
    // Single-select truncates extra IDs and clamps persist to false when allow_persist=false.
    assert!(svc.confirm("req-1", vec!["DP-1".to_owned(), "eDP-1".to_owned()], true));
    let (accepted1, ids_json1, persist1) = rx1
        .try_recv()
        .expect("req-1 reply ready")
        .expect("req-1 ok");
    assert!(accepted1);
    assert_eq!(ids_json1, r#"["DP-1"]"#);
    assert!(!persist1);

    // Queue advances to req-2.
    let snap2 = svc.snapshot();
    assert_eq!(snap2.queue_len, 1);
    assert_eq!(
        snap2.active.as_ref().map(|r| r.request_id.as_str()),
        Some("req-2")
    );

    // Multi-select deduplicates and preserves order + persist=true.
    assert!(svc.confirm(
        "req-2",
        vec![
            "DP-1".to_owned(),
            "win-42".to_owned(),
            "DP-1".to_owned(),
            "invalid".to_owned(),
        ],
        true,
    ));
    let (accepted2, ids_json2, persist2) = rx2
        .try_recv()
        .expect("req-2 reply ready")
        .expect("req-2 ok");
    assert!(accepted2);
    assert_eq!(ids_json2, r#"["DP-1","win-42"]"#);
    assert!(persist2);
    assert_empty(&svc);
}

#[test]
fn cancels_active_and_queued_requests_cleanly() {
    let svc = PortalPickerService::offline();
    let mut rx1 = svc.enqueue_test_request(sample_request("req-1", false, false));
    let mut rx2 = svc.enqueue_test_request(sample_request("req-2", false, false));

    // Cancel second (queued) request first -> first stays active.
    assert!(svc.cancel("req-2"));
    let reply = rx2
        .try_recv()
        .expect("req-2 cancel ready")
        .expect("req-2 cancel ok");
    assert_cancelled(reply);
    assert_eq!(svc.snapshot().queue_len, 1);
    assert_eq!(
        svc.snapshot()
            .active
            .as_ref()
            .map(|r| r.request_id.as_str()),
        Some("req-1")
    );

    assert_unknown_cancellations_rejected(&svc);

    // Cancel active request.
    assert!(svc.cancel("req-1"));
    let reply = rx1
        .try_recv()
        .expect("req-1 cancel ready")
        .expect("req-1 cancel ok");
    assert_cancelled(reply);
    assert_eq!(svc.snapshot().queue_len, 0);
    assert!(svc.snapshot().active.is_none());
}

#[test]
fn resolves_pending_requests_on_stop_and_drop_shutdown() {
    // 1. Explicit stop().
    let svc = PortalPickerService::offline();
    let mut rx = svc.enqueue_test_request(sample_request("req-stop", false, false));
    svc.stop();
    assert_eq!(svc.snapshot().queue_len, 0);
    let res = rx.try_recv().expect("stop reply ready");
    assert!(matches!(res, Err(PortalPickerDbusError::Cancelled(_))));

    // 2. Drop-on-shutdown without calling stop().
    let mut drop_rx = {
        let ephemeral = PortalPickerService::offline();
        ephemeral.enqueue_test_request(sample_request("req-drop", false, false))
    };
    let drop_res = drop_rx.try_recv().expect("drop reply ready");
    assert!(matches!(drop_res, Err(PortalPickerDbusError::Cancelled(_))));
}

#[test]
fn parses_and_validates_pick_sources_payload() {
    let opts = r#"{"allow_monitors":true,"allow_windows":false,"multiple":true,"allow_persist":true,"cursor_mode":4}"#;
    let candidates = r#"[{"id":"DP-1","kind":"monitor","title":"DP-1","subtitle":"3840x2160","width":3840,"height":2160}]"#;
    let req = parse_pick_sources_payload(
        "req-42".to_owned(),
        "com.obsproject.Studio".to_owned(),
        opts,
        candidates,
    )
    .expect("valid payload");
    assert_eq!(req.request_id, "req-42");
    assert_eq!(req.app_id, "com.obsproject.Studio");
    assert_monitor_options(&req);
    assert_eq!(req.candidates.len(), 1);
    assert_eq!(req.candidates[0].kind, PortalSourceKind::Monitor);

    // Empty options/candidates use defaults.
    let defaulted = parse_pick_sources_payload("req-default".to_owned(), String::new(), "", "")
        .expect("default payload");
    assert_source_policy(&defaulted, true);
    assert!(!defaulted.multiple);
    assert_eq!(defaulted.cursor_mode, 1);

    assert_invalid_payloads();
}

#[test]
fn rejects_empty_candidates_and_disallowed_source_kinds() {
    let svc = PortalPickerService::offline();

    // 1. Empty candidates list must reject all confirm attempts (never accept arbitrary IDs).
    let mut empty_req = sample_request("req-empty", true, true);
    empty_req.candidates.clear();
    let _rx_empty = svc.enqueue_test_request(empty_req);
    assert!(!svc.confirm("req-empty", vec!["DP-1".to_owned()], true));
    assert_eq!(svc.snapshot().queue_len, 1);
    assert!(svc.cancel("req-empty"));

    // 2. allow_monitors = false must reject Monitor candidates while allowing Window candidates.
    let mut windows_only = sample_request("req-win-only", true, false);
    windows_only.allow_monitors = false;
    let mut rx_win = svc.enqueue_test_request(windows_only);
    assert!(!svc.confirm(
        "req-win-only",
        vec!["DP-1".to_owned(), "eDP-1".to_owned()],
        false
    ));
    assert_eq!(svc.snapshot().queue_len, 1);
    assert!(svc.confirm(
        "req-win-only",
        vec!["DP-1".to_owned(), "win-42".to_owned()],
        false,
    ));
    let (accepted_win, ids_win, _) = rx_win
        .try_recv()
        .expect("win-only reply")
        .expect("win-only ok");
    assert!(accepted_win);
    assert_eq!(ids_win, r#"["win-42"]"#);

    // 3. allow_windows = false must reject Window candidates while allowing Monitor candidates.
    let mut monitors_only = sample_request("req-mon-only", true, false);
    monitors_only.allow_windows = false;
    let mut rx_mon = svc.enqueue_test_request(monitors_only);
    assert!(!svc.confirm("req-mon-only", vec!["win-42".to_owned()], false));
    assert_eq!(svc.snapshot().queue_len, 1);
    assert!(svc.confirm(
        "req-mon-only",
        vec!["win-42".to_owned(), "DP-1".to_owned()],
        false,
    ));
    let (accepted_mon, ids_mon, _) = rx_mon
        .try_recv()
        .expect("mon-only reply")
        .expect("mon-only ok");
    assert!(accepted_mon);
    assert_eq!(ids_mon, r#"["DP-1"]"#);
}

fn assert_invalid_selections_rejected(svc: &PortalPickerService) {
    // Empty or unknown-only candidate selection is rejected and leaves request active.
    assert!(!svc.confirm("req-1", Vec::new(), false));
    assert!(!svc.confirm("req-1", vec!["nonexistent".to_owned()], false));
    assert_eq!(svc.snapshot().queue_len, 2);
}

fn assert_unknown_cancellations_rejected(svc: &PortalPickerService) {
    assert!(!svc.cancel("missing"));
    assert!(!svc.cancel(""));
}

fn assert_source_policy(req: &PortalPickerRequest, windows_allowed: bool) {
    assert!(req.allow_monitors);
    assert_eq!(req.allow_windows, windows_allowed);
}

fn assert_monitor_options(req: &PortalPickerRequest) {
    assert_source_policy(req, false);
    assert!(req.multiple);
    assert!(req.allow_persist);
    assert_eq!(req.cursor_mode, 4);
}

fn assert_invalid_payloads() {
    // Reject invalid request_id, malformed JSON, and empty candidate IDs.
    for id in ["", "bad\nid"] {
        assert!(parse_pick_sources_payload(id.to_owned(), String::new(), "{}", "[]").is_err());
    }
    assert!(
        parse_pick_sources_payload("req-bad-json".to_owned(), String::new(), "{", "[]").is_err()
    );
    assert!(
        parse_pick_sources_payload(
            "req-empty-cand".to_owned(),
            String::new(),
            "{}",
            r#"[{"id":"","kind":"monitor","title":"bad"}]"#,
        )
        .is_err()
    );
}

#[test]
fn enrich_portal_picker_snapshot_prefers_dynamic_window_icon_and_falls_back_to_desktop() {
    let mut app_entry = crate::launcher::DesktopApp {
        id: "apps.notes".to_owned(),
        desktop_id: "org.example.Notes.desktop".to_owned(),
        name: "Notes".to_owned(),
        generic_name: String::new(),
        comment: String::new(),
        exec: "notes".to_owned(),
        raw_exec: "notes".to_owned(),
        desktop_file: std::path::PathBuf::from("/usr/share/applications/org.example.Notes.desktop"),
        icon_name: "notes-desktop".to_owned(),
        icon_path: Some(std::path::PathBuf::from("/usr/share/icons/notes.png")),
        categories: Vec::new(),
        keywords: Vec::new(),
        startup_wm_class: Some("org.example.Notes".to_owned()),
        terminal: false,
        prefers_non_default_gpu: false,
        badge: crate::launcher::AppBadge::None,
    };
    app_entry.id = "org.example.Notes".to_owned();
    let launcher = crate::launcher::LauncherSnapshot {
        apps: vec![app_entry],
        open_windows: vec![
            crate::launcher::OpenWindowEntry {
                window_id: 1,
                app_id: "org.example.Notes".to_owned(),
                title: "Scratchpad".to_owned(),
                workspace_id: 1,
                focused: true,
                floating: false,
                fullscreen: false,
                icon_name: Some("notes-dynamic".to_owned()),
                icon_path: Some("/run/user/1000/win-1.png".to_owned()),
            },
            crate::launcher::OpenWindowEntry {
                window_id: 2,
                app_id: "org.example.Notes".to_owned(),
                title: "Duplicate".to_owned(),
                workspace_id: 1,
                focused: false,
                floating: false,
                fullscreen: false,
                icon_name: Some("icon-a".to_owned()),
                icon_path: Some("/run/user/1000/win-2.png".to_owned()),
            },
            crate::launcher::OpenWindowEntry {
                window_id: 3,
                app_id: "org.example.Notes".to_owned(),
                title: "Duplicate".to_owned(),
                workspace_id: 1,
                focused: false,
                floating: false,
                fullscreen: false,
                icon_name: Some("icon-b".to_owned()),
                icon_path: Some("/run/user/1000/win-3.png".to_owned()),
            },
        ],
        ..crate::launcher::LauncherSnapshot::default()
    };

    let mut snap = PortalPickerSnapshot {
        active: Some(PortalPickerRequest {
            request_id: "req-icons".to_owned(),
            app_id: "org.mozilla.firefox".to_owned(),
            mode: PortalPickerMode::ScreenCast,
            allow_monitors: true,
            allow_windows: true,
            multiple: false,
            allow_persist: false,
            cursor_mode: 1,
            wallpaper: None,
            shortcuts: None,
            remote_desktop: None,
            input_capture: None,
            candidates: vec![
                sample_candidate("mon:DP-1", PortalSourceKind::Monitor, "DP-1"),
                PortalCandidate {
                    id: "win:1".to_owned(),
                    kind: PortalSourceKind::Window,
                    title: "Scratchpad".to_owned(),
                    subtitle: "org.example.Notes".to_owned(),
                    app_id: Some("org.example.Notes".to_owned()),
                    width: 0,
                    height: 0,
                    thumbnail_path: None,
                    icon_name: None,
                    icon_path: None,
                },
                PortalCandidate {
                    id: "win:dup".to_owned(),
                    kind: PortalSourceKind::Window,
                    title: "Duplicate".to_owned(),
                    subtitle: "org.example.Notes".to_owned(),
                    app_id: Some("org.example.Notes".to_owned()),
                    width: 0,
                    height: 0,
                    thumbnail_path: None,
                    icon_name: None,
                    icon_path: None,
                },
                PortalCandidate {
                    id: "win:other".to_owned(),
                    kind: PortalSourceKind::Window,
                    title: "Unmatched".to_owned(),
                    subtitle: "org.example.Notes".to_owned(),
                    app_id: Some("org.example.Notes".to_owned()),
                    width: 0,
                    height: 0,
                    thumbnail_path: None,
                    icon_name: None,
                    icon_path: None,
                },
            ],
        }),
        queue_len: 1,
        launcher_enriched_icons: None,
    };

    assert!(enrich_portal_picker_snapshot_from_launcher(
        &mut snap, &launcher
    ));
    let cands = &snap.active.as_ref().expect("active").candidates;
    assert_eq!(cands[0].icon_name, None);
    assert_eq!(cands[0].icon_path, None);
    assert_eq!(cands[1].icon_name.as_deref(), Some("notes-dynamic"));
    assert_eq!(
        cands[1].icon_path.as_deref(),
        Some("/run/user/1000/win-1.png")
    );
    // Ambiguous duplicate (app_id, title) with conflicting icons falls back to .desktop icon.
    assert_eq!(cands[2].icon_name.as_deref(), Some("notes-desktop"));
    assert_eq!(
        cands[2].icon_path.as_deref(),
        Some("/usr/share/icons/notes.png")
    );
    assert_eq!(cands[3].icon_name.as_deref(), Some("notes-desktop"));
    assert_eq!(
        cands[3].icon_path.as_deref(),
        Some("/usr/share/icons/notes.png")
    );

    // Updating or clearing the dynamic icon refreshes previously launcher-enriched entries.
    let mut updated_launcher = launcher.clone();
    updated_launcher.open_windows[0].icon_path = Some("/run/user/1000/win-2.png".to_owned());
    assert!(enrich_portal_picker_snapshot_from_launcher(
        &mut snap,
        &updated_launcher
    ));
    assert_eq!(
        snap.active.as_ref().expect("active").candidates[1]
            .icon_path
            .as_deref(),
        Some("/run/user/1000/win-2.png")
    );
    updated_launcher.open_windows[0].icon_path = None;
    updated_launcher.open_windows[0].icon_name = None;
    assert!(enrich_portal_picker_snapshot_from_launcher(
        &mut snap,
        &updated_launcher
    ));
    assert_eq!(
        snap.active.as_ref().expect("active").candidates[1].icon_path,
        None
    );

    let long_name = "a".repeat(256);
    assert_eq!(crate::launcher::sanitize_window_icon_name(&long_name), None);
    assert_eq!(
        crate::launcher::sanitize_window_icon_name(&"a".repeat(255)),
        Some("a".repeat(255).as_str())
    );
    let parsed = parse_pick_sources_payload(
        "req-sanitize".to_owned(),
        "app".to_owned(),
        "{}",
        &format!(
            r#"[{{"id":"w1","kind":"window","title":"T","icon_name":"{long_name}","icon_path":"relative/../bad.png"}},{{"id":"w2","kind":"window","title":"T2","icon_name":"ok-icon","icon_path":"/tmp/ok.png"}}]"#
        ),
    )
    .expect("parse");
    assert_eq!(parsed.candidates[0].icon_name, None);
    assert_eq!(parsed.candidates[0].icon_path, None);
    assert_eq!(parsed.candidates[1].icon_name.as_deref(), Some("ok-icon"));
    assert_eq!(
        parsed.candidates[1].icon_path.as_deref(),
        Some("/tmp/ok.png")
    );
}

#[test]
fn wallpaper_preview_payload_validation_and_confirm_cancel_lifecycle() {
    assert!(
        parse_wallpaper_preview_payload(
            "wp-bad-target".to_owned(),
            "app".to_owned(),
            "panel".to_owned(),
            "{}",
        )
        .is_err()
    );
    assert!(
        parse_wallpaper_preview_payload(
            "wp-rel-path".to_owned(),
            "app".to_owned(),
            "both".to_owned(),
            r#"{"preview_path":"relative/preview.png"}"#,
        )
        .is_err()
    );
    assert!(
        parse_wallpaper_preview_payload(
            "wp-ctrl".to_owned(),
            "app".to_owned(),
            "both".to_owned(),
            r#"{"filename":"bad\nname.png"}"#,
        )
        .is_err()
    );

    let req = parse_wallpaper_preview_payload(
        "wp-ok-1".to_owned(),
        "org.example.Viewer".to_owned(),
        "lockscreen".to_owned(),
        r#"{"filename":"sky.png","preview_path":"/tmp/sky.png","width":1920,"height":1080}"#,
    )
    .expect("valid wallpaper preview payload");
    assert_eq!(req.mode, PortalPickerMode::WallpaperPreview);
    assert_eq!(
        req.wallpaper.as_ref().map(|w| w.target.as_str()),
        Some("lockscreen")
    );

    let svc = PortalPickerService::offline();
    let mut rx = svc.enqueue_test_request(req);
    assert!(!svc.confirm("wp-ok-1", vec![], false));
    assert!(!svc.confirm("wp-ok-1", vec!["wrong".to_owned()], false));
    assert!(svc.confirm(
        "wp-ok-1",
        vec![WALLPAPER_PREVIEW_CONFIRM_ID.to_owned()],
        false,
    ));
    let reply = rx.try_recv().expect("reply").expect("ok");
    assert_eq!(reply, (true, r#"["wallpaper"]"#.to_owned(), false));
    assert_empty(&svc);

    let req2 = parse_wallpaper_preview_payload(
        "wp-cancel-1".to_owned(),
        "org.example.Viewer".to_owned(),
        "background".to_owned(),
        "{}",
    )
    .expect("valid cancel payload");
    let mut rx2 = svc.enqueue_test_request(req2);
    assert!(svc.cancel("wp-cancel-1"));
    assert_cancelled(rx2.try_recv().expect("cancel reply").expect("ok"));
}

#[test]
fn remote_desktop_payload_validation_and_subset_enforcement() {
    assert!(
        parse_remote_desktop_payload(
            "rd-bad-bits".to_owned(),
            "app".to_owned(),
            r#"{"device_types":8,"has_screencast":false}"#,
            "[]",
        )
        .is_err()
    );
    assert!(
        parse_remote_desktop_payload(
            "rd-empty-standalone".to_owned(),
            "app".to_owned(),
            r#"{"device_types":0,"has_screencast":false}"#,
            "[]",
        )
        .is_err()
    );
    assert!(
        parse_remote_desktop_payload(
            "rd-standalone-cands".to_owned(),
            "app".to_owned(),
            r#"{"device_types":3,"has_screencast":false}"#,
            r#"[{"id":"mon:DP-1","kind":"monitor","title":"DP-1"}]"#,
        )
        .is_err()
    );

    let standalone = parse_remote_desktop_payload(
        "rd-ok-1".to_owned(),
        "com.rustdesk.RustDesk".to_owned(),
        r#"{"device_types":3,"has_screencast":false,"allow_persist":true}"#,
        "[]",
    )
    .expect("valid standalone request");
    assert_eq!(standalone.mode, PortalPickerMode::RemoteDesktop);

    let svc = PortalPickerService::offline();
    let mut rx = svc.enqueue_test_request(standalone);
    assert!(!svc.confirm(
        "rd-ok-1",
        vec![r#"{"device_types":7,"selected_ids":[]}"#.to_owned()],
        true
    ));
    assert!(!svc.confirm(
        "rd-ok-1",
        vec![r#"{"device_types":0,"selected_ids":[]}"#.to_owned()],
        true
    ));
    assert!(!svc.confirm(
        "rd-ok-1",
        vec![r#"{"device_types":2,"selected_ids":["mon:DP-1"]}"#.to_owned()],
        true,
    ));
    assert!(svc.confirm(
        "rd-ok-1",
        vec![r#"{"device_types":2,"selected_ids":[]}"#.to_owned()],
        true
    ));
    assert_eq!(
        rx.try_recv().expect("reply").expect("ok"),
        (
            true,
            r#"["{\"device_types\":2,\"selected_ids\":[]}"]"#.to_owned(),
            true
        )
    );

    let combined = parse_remote_desktop_payload(
        "rd-comb-1".to_owned(),
        "com.rustdesk.RustDesk".to_owned(),
        r#"{"device_types":7,"has_screencast":true,"allow_monitors":true,"allow_windows":false,"multiple":false,"allow_persist":true}"#,
        r#"[{"id":"monitor:DP-1","kind":"monitor","title":"DP-1"},{"id":"window:1","kind":"window","title":"Win"}]"#,
    )
    .expect("valid combined request");
    let mut rx_comb = svc.enqueue_test_request(combined);
    assert!(!svc.confirm(
        "rd-comb-1",
        vec![r#"{"device_types":3,"selected_ids":["window:1"]}"#.to_owned()],
        true,
    ));
    assert!(!svc.confirm(
        "rd-comb-1",
        vec![r#"{"device_types":3,"selected_ids":[]}"#.to_owned()],
        true,
    ));
    assert!(svc.confirm(
        "rd-comb-1",
        vec![r#"{"device_types":3,"selected_ids":["monitor:DP-1"]}"#.to_owned()],
        true,
    ));
    assert_eq!(
        rx_comb.try_recv().expect("reply").expect("ok"),
        (
            true,
            r#"["{\"device_types\":3,\"selected_ids\":[\"monitor:DP-1\"]}"]"#.to_owned(),
            true
        )
    );
}

#[test]
fn input_capture_payload_validation_and_subset_enforcement() {
    assert!(
        parse_input_capture_payload(
            "ic-bad-1".to_owned(),
            "com.deskflow.Deskflow".to_owned(),
            r#"{"capabilities":0,"allow_persist":false}"#,
        )
        .is_err()
    );
    assert!(
        parse_input_capture_payload(
            "ic-bad-2".to_owned(),
            "com.deskflow.Deskflow".to_owned(),
            r#"{"capabilities":8,"allow_persist":false}"#,
        )
        .is_err()
    );

    let req = parse_input_capture_payload(
        "ic-ok-1".to_owned(),
        "com.deskflow.Deskflow".to_owned(),
        r#"{"capabilities":3,"allow_persist":true}"#,
    )
    .expect("valid input capture request");
    assert_eq!(req.mode, PortalPickerMode::InputCapture);
    assert_eq!(req.input_capture.as_ref().map(|s| s.capabilities), Some(3));

    let svc = PortalPickerService::offline();
    let mut rx = svc.enqueue_test_request(req);
    assert!(!svc.confirm("ic-ok-1", vec![r#"{"capabilities":0}"#.to_owned()], true));
    assert!(!svc.confirm("ic-ok-1", vec![r#"{"capabilities":4}"#.to_owned()], true));
    assert!(svc.confirm("ic-ok-1", vec![r#"{"capabilities":2}"#.to_owned()], true));
    assert_eq!(
        rx.try_recv().expect("reply").expect("ok"),
        (true, r#"["{\"capabilities\":2}"]"#.to_owned(), true)
    );
}
