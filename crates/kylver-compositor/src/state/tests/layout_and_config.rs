use super::*;

#[test]
fn set_layout_resolves_short_and_full_ids_and_rejects_unknown() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let theme_store = ThemeStore::load_from_paths(None, Some(tmp.path().join("theme.toml")));
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-state-set-layout-test".to_owned(),
        Size::new(1280, 720),
        false,
        Some(&layouts_dir),
        None,
        None,
        theme_store,
    )
    .expect("init KylverState");

    // Full ID (case-insensitive / trimmed)
    let res = state
        .set_layout("  kylver.dwindle  ")
        .expect("set full dwindle id");
    assert_eq!(res, "kylver.dwindle");
    assert_eq!(state.core.active_layout_id(), "kylver.dwindle");

    // Direct switch back via short name ("master")
    let res = state.set_layout("master").expect("set short master id");
    assert_eq!(res, "kylver.master");
    assert_eq!(state.core.active_layout_id(), "kylver.master");

    // Short name ("scroll") with uppercase to verify case-insensitive matching
    let res = state.set_layout("SCROLL").expect("set short scroll id");
    assert_eq!(res, "kylver.scroll");
    assert_eq!(state.core.active_layout_id(), "kylver.scroll");

    // Setting the already-active layout succeeds without changing layout or dirtying redraw
    state.needs_redraw = false;
    let res = state
        .set_layout("kylver.scroll")
        .expect("re-set already active scroll id");
    assert_eq!(res, "kylver.scroll");
    assert_eq!(state.core.active_layout_id(), "kylver.scroll");
    assert!(!state.needs_redraw);

    // Unknown and empty IDs return Err and leave active layout untouched
    let err = state
        .set_layout("nonexistent")
        .expect_err("reject unknown layout");
    assert!(err.contains("nonexistent"));
    assert_eq!(state.core.active_layout_id(), "kylver.scroll");

    let empty_err = state.set_layout("   ").expect_err("reject empty layout");
    assert!(empty_err.contains("not registered"));
    assert_eq!(state.core.active_layout_id(), "kylver.scroll");
}

#[test]
fn workspace_layouts_persist_across_restart_and_hotkey_does_not_cycle() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    let layouts_toml = tmp.path().join("layouts.toml");
    let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");

    // Session 1: verify SwitchWorkspace(1) does not cycle layout, CycleWorkspaceLayout &
    // set_layout persist per-workspace selections to `layouts.toml`.
    {
        let display: Display<KylverState> = Display::new().expect("display 1");
        let theme_store = ThemeStore::load_from_paths(None, Some(theme_path.clone()));
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-persist-layouts-1".to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            None,
            None,
            theme_store,
        )
        .expect("init state 1");

        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.active_layout_id(), "kylver.master");

        // Repeating Mod+1 (`SwitchWorkspace(1)`) must NOT cycle layout or create layouts.toml.
        state.dispatch(Action::SwitchWorkspace(1));
        assert_eq!(state.core.active_layout_id(), "kylver.master");
        assert!(!layouts_toml.exists());

        // Clicking the workspace bar icon (`CycleWorkspaceLayout`) advances ws 1 -> dwindle
        // and persists `layouts.toml`.
        state.dispatch(Action::CycleWorkspaceLayout);
        assert_eq!(state.core.active_layout_id(), "kylver.dwindle");
        assert!(layouts_toml.is_file());

        // Switch to ws 2 and pick floating -> both ws 1 and ws 2 are persisted.
        state.dispatch(Action::SwitchWorkspace(2));
        let _ = state.set_layout("floating").expect("set ws2 floating");
        assert_eq!(state.core.workspace_layout_id(1), "kylver.dwindle");
        assert_eq!(state.core.workspace_layout_id(2), "kylver.floating");

        let saved = WorkspaceLayoutConfig::load_from_path(&layouts_toml).expect("load saved");
        assert_eq!(
            saved.workspaces.get(&1).map(String::as_str),
            Some("kylver.dwindle")
        );
        assert_eq!(
            saved.workspaces.get(&2).map(String::as_str),
            Some("kylver.floating")
        );
    }

    // Session 2: fresh compositor restores both persisted workspace layouts on startup,
    // and live-reloads external edits to `layouts.toml`.
    {
        let display: Display<KylverState> = Display::new().expect("display 2");
        let theme_store = ThemeStore::load_from_paths(None, Some(theme_path.clone()));
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-persist-layouts-2".to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            None,
            None,
            theme_store,
        )
        .expect("init state 2");

        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.active_layout_id(), "kylver.dwindle");
        assert_eq!(state.core.workspace_layout_id(2), "kylver.floating");

        // External edit to layouts.toml updates live state via reload_workspace_layouts().
        std::fs::write(
            &layouts_toml,
            "[workspaces]\n1 = \"scroll\"\n3 = \"floating\"\n",
        )
        .expect("write external layouts.toml");
        state.reload_workspace_layouts();
        assert_eq!(state.core.workspace_layout_id(1), "kylver.scroll");
        assert_eq!(state.core.workspace_layout_id(2), "kylver.master");
        assert_eq!(state.core.workspace_layout_id(3), "kylver.floating");
    }

    // Session 3: explicit `--layout` CLI/test override takes precedence on workspace 1 while
    // still restoring other persisted workspaces.
    {
        let display: Display<KylverState> = Display::new().expect("display 3");
        let theme_store = ThemeStore::load_from_paths(None, Some(theme_path));
        let state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-persist-layouts-3".to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            None,
            Some("kylver.master"),
            theme_store,
        )
        .expect("init state 3");

        assert_eq!(state.core.workspace_layout_id(1), "kylver.master");
        assert_eq!(state.core.workspace_layout_id(3), "kylver.floating");
    }
}

#[test]
fn decorations_dirty_skips_idle_and_geometry_ticks_and_tracks_all_mutations_and_overview_scale() {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-state-deco-dirty-test".to_owned(),
        Size::new(1280, 720),
        false,
        Some(&layouts_dir),
        None,
        None,
        ThemeStore::load_from_paths(None, None),
    )
    .expect("init KylverState");

    let step_16ms = |state: &mut KylverState| -> bool {
        state.last_tick = Instant::now()
            .checked_sub(std::time::Duration::from_millis(16))
            .unwrap_or(state.last_tick);
        state.tick_animations()
    };

    // 1. Starts dirty, clears on first tick, stays clean across idle ticks.
    assert!(state.decorations_dirty);
    assert_eq!(state.decoration_sync_count, 0);
    let _ = step_16ms(&mut state);
    assert!(!state.decorations_dirty);
    assert_eq!(state.decoration_sync_count, 1);

    for _ in 0..5 {
        assert!(!step_16ms(&mut state));
    }
    assert!(!state.decorations_dirty);
    assert_eq!(
        state.decoration_sync_count, 1,
        "idle ticks must not re-sync decorations"
    );

    // 2. Add two windows and settle their spawn scale pop-in.
    let w1 = state.core.allocate_window_id();
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::WindowAdded { id: w2 });
    assert!(state.decorations_dirty);

    for _ in 0..180 {
        if !step_16ms(&mut state) {
            break;
        }
    }
    assert!(!state.reconciler.is_animating());
    assert!(!state.reconciler.is_scale_animating());
    assert!(!state.decorations_dirty);
    let count_after_spawn = state.decoration_sync_count;
    for _ in 0..5 {
        assert!(!step_16ms(&mut state));
    }
    assert_eq!(
        state.decoration_sync_count, count_after_spawn,
        "settled windows must not trigger decoration sync on idle ticks"
    );

    // 3. Pure geometry resize springs must sync once (from dispatch), NOT on subsequent
    //    geometry-only spring frames.
    state.dispatch(Action::ResizeFocused { dx: 120.0, dy: 0.0 });
    assert!(state.decorations_dirty);
    assert!(step_16ms(&mut state));
    assert!(!state.decorations_dirty);
    let count_after_resize_first_tick = state.decoration_sync_count;
    assert_eq!(count_after_resize_first_tick, count_after_spawn + 1);
    assert!(state.reconciler.is_animating());
    assert!(!state.reconciler.is_scale_animating());

    let mut extra_geometry_frames = 0_usize;
    for _ in 0..120 {
        let animating = step_16ms(&mut state);
        extra_geometry_frames += 1;
        if !animating {
            break;
        }
    }
    assert!(extra_geometry_frames > 1);
    assert_eq!(
        state.decoration_sync_count, count_after_resize_first_tick,
        "pure geometry springs must not needlessly re-sync decorations"
    );

    // 4. Focus change re-dirties decorations.
    state.dispatch(Action::FocusWindow { id: w1 });
    assert!(state.decorations_dirty);
    let before = state.decoration_sync_count;
    let _ = step_16ms(&mut state);
    assert!(!state.decorations_dirty);
    assert_eq!(state.decoration_sync_count, before + 1);

    // 5. Layout change re-dirties decorations.
    let _ = state.set_layout("dwindle").expect("switch layout");
    assert!(state.decorations_dirty);
    let before = state.decoration_sync_count;
    let _ = step_16ms(&mut state);
    assert!(!state.decorations_dirty);
    assert_eq!(state.decoration_sync_count, before + 1);

    // 6. Theme / roundness / decoration reload re-dirty decorations.
    let _ = state.set_theme_roundness(150);
    assert!(state.decorations_dirty);
    let before = state.decoration_sync_count;
    let _ = step_16ms(&mut state);
    assert!(!state.decorations_dirty);
    assert_eq!(state.decoration_sync_count, before + 1);

    let _ = state.reload_theme();
    assert!(state.decorations_dirty);
    let before = state.decoration_sync_count;
    let _ = step_16ms(&mut state);
    assert!(!state.decorations_dirty);
    assert_eq!(state.decoration_sync_count, before + 1);

    state.reload_decorations();
    assert!(state.decorations_dirty);
    let before = state.decoration_sync_count;
    let _ = step_16ms(&mut state);
    assert!(!state.decorations_dirty);
    assert_eq!(state.decoration_sync_count, before + 1);

    // 7. Window metadata change re-dirties decorations.
    state.dispatch(Action::WindowMetadataChanged {
        id: w1,
        app_id: "com.mitchellh.ghostty".to_owned(),
        title: "Ghostty".to_owned(),
    });
    assert!(state.decorations_dirty);
    let before = state.decoration_sync_count;
    let _ = step_16ms(&mut state);
    assert!(!state.decorations_dirty);
    assert_eq!(state.decoration_sync_count, before + 1);

    // Settle any pending springs before overview transition test.
    for _ in 0..180 {
        if !step_16ms(&mut state) {
            break;
        }
    }

    // 8. Overview zoom-in and zoom-out keep syncing through the EXACT final settling frame,
    //    then stop on subsequent idle ticks.
    state.dispatch(Action::OpenOverview);
    assert!(state.decorations_dirty);
    let mut synced_on_overview_settle = false;
    for _ in 0..240 {
        let scale_was_anim = state.reconciler.is_scale_animating();
        let before = state.decoration_sync_count;
        let _ = step_16ms(&mut state);
        if scale_was_anim && !state.reconciler.is_scale_animating() {
            assert_eq!(
                state.decoration_sync_count,
                before + 1,
                "overview zoom-in settling frame must sync final scale"
            );
            synced_on_overview_settle = true;
            break;
        }
    }
    assert!(synced_on_overview_settle);
    let count_settled_in = state.decoration_sync_count;
    for _ in 0..5 {
        let _ = step_16ms(&mut state);
    }
    assert_eq!(
        state.decoration_sync_count, count_settled_in,
        "settled overview must skip redundant decoration syncs"
    );

    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    assert!(state.decorations_dirty);
    let mut synced_on_close_settle = false;
    for _ in 0..240 {
        let scale_was_anim = state.reconciler.is_scale_animating();
        let before = state.decoration_sync_count;
        let _ = step_16ms(&mut state);
        if scale_was_anim && !state.reconciler.is_scale_animating() {
            assert_eq!(
                state.decoration_sync_count,
                before + 1,
                "overview zoom-out settling frame must sync final scale = 1.0"
            );
            assert_eq!(state.reconciler.visual_scale(w1), Some(1.0));
            synced_on_close_settle = true;
            break;
        }
    }
    assert!(synced_on_close_settle);
    let count_settled_out = state.decoration_sync_count;
    for _ in 0..5 {
        let _ = step_16ms(&mut state);
    }
    assert_eq!(state.decoration_sync_count, count_settled_out);
}

#[test]
fn dispatch_trims_tab_badge_cache_refreshes_while_preserving_overview_badges() {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-tab-badge-trim-test".to_owned(),
        Size::new(1280, 720),
        false,
        Some(&layouts_dir),
        None,
        Some("kylver.scroll"),
        ThemeStore::load_from_paths(None, None),
    )
    .expect("init KylverState with kylver.scroll");

    let w1 = state.core.allocate_window_id();
    let w2 = state.core.allocate_window_id();
    let w3 = state.core.allocate_window_id();

    // Each non-skipped action refreshes `tab_badge_cache` exactly ONCE (not twice!).
    let before = state.tab_badge_refresh_count;
    state.dispatch(Action::WindowAdded { id: w1 });
    assert_eq!(state.tab_badge_refresh_count, before + 1);
    state.dispatch(Action::WindowAdded { id: w2 });
    assert_eq!(state.tab_badge_refresh_count, before + 2);
    state.dispatch(Action::WindowAdded { id: w3 });
    assert_eq!(state.tab_badge_refresh_count, before + 3);

    // Combine w1 and w2 into a tabbed column.
    state.dispatch(Action::FocusWindow { id: w2 });
    let before_tab_ops = state.tab_badge_refresh_count;
    state.dispatch(Action::LayoutCommand {
        command: "consume_or_expel_left".to_owned(),
        args: std::collections::BTreeMap::new(),
    });
    assert_eq!(state.tab_badge_refresh_count, before_tab_ops + 1);
    state.dispatch(Action::LayoutCommand {
        command: "toggle_column_tabbed_display".to_owned(),
        args: std::collections::BTreeMap::new(),
    });
    assert_eq!(state.tab_badge_refresh_count, before_tab_ops + 2);

    // High-frequency / focus-only actions MUST skip `refresh_tab_badge_cache()` completely.
    let count_before_skips = state.tab_badge_refresh_count;
    state.dispatch(Action::FocusWindow { id: w3 });
    state.dispatch(Action::FocusWindow { id: w1 });
    state.dispatch(Action::UpdateGrab {
        pointer: (100.0, 100.0),
    });
    state.dispatch(Action::WindowCommittedSize {
        id: w1,
        size: Size::new(640, 700),
    });
    state.dispatch(Action::LayoutGesture {
        phase: GesturePhase::Update,
        fingers: 3,
        dx: 12.0,
        dy: 0.0,
        vx: 50.0,
        vy: 0.0,
    });
    assert_eq!(
        state.tab_badge_refresh_count, count_before_skips,
        "focus-only and high-frequency actions must not scan tab badges"
    );

    // Entering overview snapshots `tab_badge_cache` exactly ONCE and keeps badges accurate!
    state.dispatch(Action::OpenOverview);
    assert_eq!(
        state.tab_badge_refresh_count,
        count_before_skips + 1,
        "entering overview must snapshot tab badges once before stripping tab_strip"
    );
    assert_eq!(
        state.overview_badge_for_window(w1).as_deref(),
        Some("Tab 1/2")
    );
    assert_eq!(
        state.overview_badge_for_window(w2).as_deref(),
        Some("Tab 2/2")
    );
    assert_eq!(state.overview_badge_for_window(w3), None);

    // Overview hover/pan/filter actions also skip `refresh_tab_badge_cache()`.
    let count_in_overview = state.tab_badge_refresh_count;
    state.dispatch(Action::OverviewHoverWindow(Some(w1)));
    state.dispatch(Action::OverviewPanCamera(24.0));
    state.dispatch(Action::OverviewFilterAppend("a".to_owned()));
    state.dispatch(Action::OverviewFilterPop);
    state.dispatch(Action::OverviewFilterPopWord);
    state.dispatch(Action::OverviewFilterClear);
    state.dispatch(Action::OverviewSetFilter("test".to_owned()));
    assert_eq!(state.tab_badge_refresh_count, count_in_overview);
}

#[test]
fn fractional_scale_resolution_picks_max_entered_output_and_ceil_buffer_scale() {
    use kylver_protocol::ipc::OutputSummary;

    assert_eq!(ceil_scale_from_120(60), 1);
    assert_eq!(ceil_scale_from_120(120), 1);
    assert_eq!(ceil_scale_from_120(150), 2);
    assert_eq!(ceil_scale_from_120(180), 2);
    assert_eq!(ceil_scale_from_120(240), 2);
    assert_eq!(ceil_scale_from_120(300), 3);
    assert_eq!(ceil_scale_from_120(480), 4);

    assert_eq!(
        wl_output_transform_from_quarter_turns(0),
        wl_output::Transform::Normal
    );
    assert_eq!(
        wl_output_transform_from_quarter_turns(1),
        wl_output::Transform::_90
    );
    assert_eq!(
        wl_output_transform_from_quarter_turns(2),
        wl_output::Transform::_180
    );
    assert_eq!(
        wl_output_transform_from_quarter_turns(3),
        wl_output::Transform::_270
    );

    let def_state = SurfaceOutputState::default();
    assert!(def_state.entered.is_empty());
    assert_eq!(def_state.last_scale_120, 0);
    assert_eq!(def_state.last_transform, u8::MAX);

    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-fractional-unit".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    let out1 = state.primary_output().expect("primary output").id;
    let out2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 3840,
        height: 2160,
        refresh_mhz: 60_000,
        scale_120: 180,
        transform: 1,
        x: 1920,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });

    // Empty entered list falls back to focused output (out1 @ 1.0x, Normal).
    assert_eq!(state.resolve_preferred_scale_and_transform(&[]), (120, 0));
    // Entering only out2 returns 1.5x (180) and Rotate90 (1).
    assert_eq!(
        state.resolve_preferred_scale_and_transform(&[out2]),
        (180, 1)
    );
    // Straddling out1 (1.0x) and out2 (1.5x) picks max scale_120 (180) and its transform (1).
    assert_eq!(
        state.resolve_preferred_scale_and_transform(&[out1, out2]),
        (180, 1)
    );
}

#[test]
fn client_state_sandboxing_is_fail_closed_and_tracks_security_context() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut dh = display.handle();

    // Regular client -> not sandboxed.
    let (srv_reg, _cli_reg) = UnixStream::pair().expect("pair");
    let reg_client = dh
        .insert_client(srv_reg, Arc::new(ClientState::default()))
        .expect("insert regular client");
    assert!(!client_is_sandboxed(&reg_client));

    // Trusted shell client -> not sandboxed.
    let (srv_shell, _cli_shell) = UnixStream::pair().expect("pair");
    let shell_client = dh
        .insert_client(srv_shell, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell client");
    assert!(!client_is_sandboxed(&shell_client));

    // Sandboxed client -> sandboxed and never trusted shell.
    let ctx = SecurityContext {
        sandbox_engine: Some("flatpak".to_owned()),
        app_id: Some("org.example.App".to_owned()),
        instance_id: Some("inst-1".to_owned()),
        creator_client_id: reg_client.id(),
    };
    let sandbox_state = ClientState::sandboxed(ctx);
    assert!(sandbox_state.is_sandboxed());
    assert!(!sandbox_state.is_trusted_shell);
    let (srv_sbx, _cli_sbx) = UnixStream::pair().expect("pair");
    let sbx_client = dh
        .insert_client(srv_sbx, Arc::new(sandbox_state))
        .expect("insert sandboxed client");
    assert!(client_is_sandboxed(&sbx_client));

    // Client without ClientState attachment (e.g. XWaylandClientData) -> fail-closed sandboxed.
    struct OtherClientData;
    impl ClientData for OtherClientData {}
    let (srv_other, _cli_other) = UnixStream::pair().expect("pair");
    let other_client = dh
        .insert_client(srv_other, Arc::new(OtherClientData))
        .expect("insert non-ClientState client");
    assert!(client_is_sandboxed(&other_client));

    let _ = display.flush_clients();
}

#[test]
fn snapshot_exposes_live_urgency_and_maximized_window_state() {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-urgency-snap".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("init state");

    let w1 = state.core.allocate_window_id();
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::WindowAdded { id: w2 });
    state.dispatch(Action::SetMaximized {
        id: w2,
        maximized: true,
    });
    state.dispatch(Action::SetUrgent {
        id: w1,
        urgent: true,
    });

    let snap = state.compositor_snapshot();
    let ws1 = snap
        .workspaces
        .iter()
        .find(|w| w.id == 1)
        .expect("workspace 1 present");
    assert!(ws1.urgent, "workspace 1 should report live urgency");

    let sum1 = snap
        .windows
        .iter()
        .find(|w| w.id == w1.0)
        .expect("w1 summary");
    assert!(sum1.urgent);
    assert!(!sum1.maximized);

    let sum2 = snap
        .windows
        .iter()
        .find(|w| w.id == w2.0)
        .expect("w2 summary");
    assert!(!sum2.urgent);
    assert!(sum2.maximized);

    // Focusing w1 clears urgency from both window summary and workspace snapshot.
    state.dispatch(Action::FocusWindow { id: w1 });
    let cleared = state.compositor_snapshot();
    assert!(
        !cleared
            .workspaces
            .iter()
            .find(|w| w.id == 1)
            .expect("ws1")
            .urgent
    );
    assert!(
        !cleared
            .windows
            .iter()
            .find(|w| w.id == w1.0)
            .expect("w1")
            .urgent
    );
}

#[test]
fn settings_socket_path_uses_private_uid_fallback_when_runtime_dir_unset_or_blank() {
    let explicit = Path::new("/run/user/1000");
    assert_eq!(
        settings_socket_path_with_uid(Some(explicit), 1000),
        explicit.join(SETTINGS_SOCKET_NAME)
    );

    let fallback = settings_socket_path_with_uid(None, 4242);
    let expected_fallback = kylver_protocol::ipc::private_fallback_runtime_dir_with_uid(4242)
        .join(SETTINGS_SOCKET_NAME);
    assert_eq!(fallback, expected_fallback);
    assert_ne!(fallback, PathBuf::from("/tmp").join(SETTINGS_SOCKET_NAME));
    assert!(
        fallback
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|name| name == "kylver-runtime-4242"),
        "fallback socket must live inside private kylver-runtime-<uid> directory: {}",
        fallback.display()
    );

    // Whitespace-only XDG_RUNTIME_DIR also falls back to private per-UID directory.
    assert_eq!(
        settings_socket_path_with_uid(Some(Path::new("   ")), 4242),
        expected_fallback
    );
    assert_eq!(
        settings_socket_path_with(None),
        kylver_protocol::ipc::private_fallback_runtime_dir().join(SETTINGS_SOCKET_NAME)
    );
}

#[test]
fn spawn_process_effect_redirects_stdio_to_dev_null() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let out_path = tmp.path().join("child_fds.txt");
    let tmp_path = tmp.path().join("child_fds.txt.tmp");

    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-spawn-stdio-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");

    let script = format!(
        "fd0=$(readlink /proc/$$/fd/0); fd1=$(readlink /proc/$$/fd/1); fd2=$(readlink /proc/$$/fd/2); printf '%s\\n%s\\n%s\\n' \"$fd0\" \"$fd1\" \"$fd2\" > '{}' && mv '{}' '{}'",
        tmp_path.display(),
        tmp_path.display(),
        out_path.display()
    );
    state.dispatch(Action::Spawn {
        program: "/bin/sh".to_owned(),
        args: vec!["-c".to_owned(), script],
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while !out_path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let contents =
        std::fs::read_to_string(&out_path).expect("spawned child must record /proc/$$/fd/{0,1,2}");
    let lines: Vec<&str> = contents.lines().collect();
    assert_eq!(
        lines,
        vec!["/dev/null", "/dev/null", "/dev/null"],
        "Effect::SpawnProcess child must have /dev/null for stdin, stdout, and stderr"
    );
}

#[test]
fn workspace_count_hot_reload_updates_snapshot_and_preserves_occupied_workspaces() {
    let display = Display::<KylverState>::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-ws-count".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("state");

    // Default is 5 workspaces.
    assert_eq!(state.workspace_count(), 5);
    let initial = state.compositor_snapshot();
    assert_eq!(initial.workspace_count, 5);
    assert_eq!(
        initial
            .workspaces
            .iter()
            .map(|ws| ws.id)
            .collect::<Vec<u32>>(),
        vec![1, 2, 3, 4, 5]
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let shell_toml = dir.path().join("shell.toml");

    // Reloading shell.toml with workspace_count = 10 updates snapshot live.
    std::fs::write(&shell_toml, "workspace_count = 10\n").expect("write 10");
    state.reload_shell_toml_from_paths(std::slice::from_ref(&shell_toml));
    assert_eq!(state.workspace_count(), 10);
    let snap10 = state.compositor_snapshot();
    assert_eq!(snap10.workspace_count, 10);
    assert_eq!(
        snap10
            .workspaces
            .iter()
            .map(|ws| ws.id)
            .collect::<Vec<u32>>(),
        (1..=10).collect::<Vec<u32>>()
    );

    // Open a window on workspace 9, return to workspace 1, then lower workspace_count to 4.
    state.dispatch(Action::SwitchWorkspace(9));
    let win_id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win_id });
    state.dispatch(Action::SwitchWorkspace(1));

    std::fs::write(&shell_toml, "workspace_count = 4\n").expect("write 4");
    state.reload_shell_toml_from_paths(std::slice::from_ref(&shell_toml));
    assert_eq!(state.workspace_count(), 4);
    let snap4 = state.compositor_snapshot();
    assert_eq!(snap4.workspace_count, 4);
    assert_eq!(
        snap4
            .workspaces
            .iter()
            .map(|ws| ws.id)
            .collect::<Vec<u32>>(),
        vec![1, 2, 3, 4, 9],
        "occupied workspace 9 must remain visible when workspace_count is lowered"
    );
    assert_eq!(
        snap4
            .workspaces
            .iter()
            .find(|ws| ws.id == 9)
            .expect("ws 9")
            .window_count,
        1
    );

    // Out-of-range values clamp to 1..=10.
    std::fs::write(&shell_toml, "workspace_count = 0\n").expect("write 0");
    state.reload_shell_toml_from_paths(std::slice::from_ref(&shell_toml));
    assert_eq!(state.workspace_count(), 1);

    std::fs::write(&shell_toml, "workspace_count = 25\n").expect("write 25");
    state.reload_shell_toml_from_paths(&[shell_toml]);
    assert_eq!(state.workspace_count(), 10);
}
