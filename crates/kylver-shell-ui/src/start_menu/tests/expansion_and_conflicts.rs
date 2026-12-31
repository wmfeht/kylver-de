// SPDX-License-Identifier: MIT

use std::sync::atomic::{AtomicUsize, Ordering};

use kylver_luau::NormalizedPredicate;
use kylver_services::launcher::{
    DisplayRow, LauncherActionKind, MenuKind, ProviderRegistry, RowSection, SearchContext,
    SearchProvider,
};

use super::*;

struct DummyPrefixProvider {
    id: &'static str,
    prefix: &'static str,
    priority: u16,
    calls: Arc<AtomicUsize>,
}

impl SearchProvider for DummyPrefixProvider {
    fn id(&self) -> &str {
        self.id
    }

    fn priority(&self) -> u16 {
        self.priority
    }

    fn predicates(&self) -> Vec<NormalizedPredicate> {
        NormalizedPredicate::prefix(self.prefix)
            .into_iter()
            .collect()
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.trimmed_query.starts_with(self.prefix)
    }

    fn query(&self, _ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Vec::new()
    }
}

struct DummyAsyncProvider {
    id: &'static str,
    prefix: &'static str,
    calls: Arc<AtomicUsize>,
}

impl SearchProvider for DummyAsyncProvider {
    fn id(&self) -> &str {
        self.id
    }

    fn is_async(&self) -> bool {
        true
    }

    fn predicates(&self) -> Vec<NormalizedPredicate> {
        NormalizedPredicate::prefix(self.prefix)
            .into_iter()
            .collect()
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.trimmed_query.starts_with(self.prefix)
    }

    fn query(&self, _ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Vec::new()
    }
}

fn many_apps_snapshot(pin_count: usize, app_count: usize) -> ShellSnapshot {
    let apps: Vec<DesktopApp> = (1..=app_count)
        .map(|n| {
            sample_app(
                &format!("item-{n:02}"),
                &format!("Item {n:02}"),
                &format!("item-{n:02}"),
                &[],
            )
        })
        .collect();
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let mut launcher = LauncherSnapshot::offline();
    launcher.apps = apps;
    launcher.menu_tree = menu_tree;
    launcher.pins = PinStore::from_ids((1..=pin_count).map(|n| format!("apps.item-{n:02}")));
    launcher.open_windows = vec![OpenWindowEntry {
        window_id: 99,
        app_id: "firefox".to_owned(),
        title: "Docs Window".to_owned(),
        workspace_id: 1,
        focused: true,
        floating: false,
        fullscreen: false,
        icon_name: None,
        icon_path: None,
    }];
    let mut snap = ServiceHub::offline().snapshot();
    snap.launcher = Arc::new(launcher);
    snap.config.launcher = default_test_config();
    snap
}

fn rect_y<S>(rt: &CpuPanelRuntime<S>, key: &str) -> f32 {
    rt.runtime()
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect[1])
        .unwrap_or_else(|| panic!("missing element {key}"))
}

fn assert_top_anchored(
    panel: &RunePanelComponent<StartMenuState>,
    (base_panel_y, base_query_y): (f32, f32),
    step: &str,
) {
    let rt = panel.cpu_runtime();
    let py = rect_y(rt, "startmenu-panel");
    let qy = rect_y(rt, QUERY_FIELD_KEY);
    assert!(
        (py - base_panel_y).abs() <= 0.5,
        "{step}: panel top drifted {base_panel_y} -> {py}"
    );
    assert!(
        (qy - base_query_y).abs() <= 0.5,
        "{step}: query top drifted {base_query_y} -> {qy}"
    );
}

fn step_query_sequence(
    panel: &mut RunePanelComponent<StartMenuState>,
    dispatcher: &ShellDispatcher,
    base: (f32, f32),
) {
    for (q, label) in [
        ("Item 01", "1 result"),
        ("Item", "8+ results"),
        ("Item 0", "subset results"),
        ("zzzz-no-match", "0 results"),
        ("", "cleared"),
    ] {
        panel.cpu_runtime_mut().update_state(|s, _| {
            s.set_query(q);
            true
        });
        panel.step_frame(FRAME, dispatcher).expect(label);
        assert_top_anchored(panel, base, label);
    }
}

fn is_conflict_report(action: &ShellAction) -> bool {
    matches!(action, ShellAction::ReportLauncherDiagnostics(diag) if !diag.conflicts.is_empty())
}

fn step_conflict_cycle(
    panel: &mut RunePanelComponent<StartMenuState>,
    dispatcher: &ShellDispatcher,
    rx: &mpsc::Receiver<ShellAction>,
    base: (f32, f32),
) {
    let mut conflicting = ProviderRegistry::default_built_in();
    let c1 = Arc::new(AtomicUsize::new(0));
    let c2 = Arc::new(AtomicUsize::new(0));
    conflicting.register(Arc::new(DummyPrefixProvider {
        id: "user.a",
        prefix: "@",
        priority: 1,
        calls: Arc::clone(&c1),
    }));
    conflicting.register(Arc::new(DummyPrefixProvider {
        id: "user.b",
        prefix: "@",
        priority: 99,
        calls: Arc::clone(&c2),
    }));
    panel.cpu_runtime_mut().update_state(|s, _| {
        s.set_provider_registry(conflicting);
        s.set_query("@Docs");
        true
    });
    panel.step_frame(FRAME, dispatcher).expect("conflict shown");
    assert_top_anchored(panel, base, "conflict shown");
    assert!(
        panel
            .cpu_runtime()
            .runtime()
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("startmenu-conflict-banner"))
    );
    assert_eq!(c1.load(Ordering::Relaxed), 0);
    assert_eq!(c2.load(Ordering::Relaxed), 0);

    panel.cpu_runtime_mut().update_state(|s, _| {
        s.set_provider_registry(ProviderRegistry::default_built_in());
        true
    });
    panel.cpu_runtime_mut().runtime_mut().settle_all();
    panel
        .step_frame(FRAME, dispatcher)
        .expect("conflict cleared");
    assert_top_anchored(panel, base, "conflict cleared");
    assert!(
        panel
            .cpu_runtime()
            .runtime()
            .state
            .active_conflict_banner()
            .is_none()
    );
    assert!(
        !panel
            .cpu_runtime()
            .runtime()
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("startmenu-conflict-banner"))
    );

    let conflict_reports: Vec<_> = rx.try_iter().filter(is_conflict_report).collect();
    assert_eq!(conflict_reports.len(), 1);
}

fn verify_fixed_top_edge(viewport: (f32, f32), scale: f32, animations: bool) {
    let snap = many_apps_snapshot(5, 12);
    let look = KylverLook {
        animations,
        ..KylverLook::default()
    };
    let mut state = StartMenuState::from_snapshot(&snap);
    state.look = look;
    let mut panel = StartMenu::from_state(state)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("panel");
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.set_viewport(viewport, scale);
    panel.set_visible(true);
    panel.step_frame(FRAME, &dispatcher).expect("frame 0");

    let base = (
        rect_y(panel.cpu_runtime(), "startmenu-panel"),
        rect_y(panel.cpu_runtime(), QUERY_FIELD_KEY),
    );
    let [base_x, base_y, base_w, base_h] = panel
        .cpu_runtime()
        .runtime()
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some("startmenu-panel"))
        .expect("panel rect")
        .rect;
    let expected_x = (viewport.0 - base_w) * 0.5;
    let inset = panel.cpu_runtime().runtime().state.effective_top_inset();
    let expected_y = PanelAnchor::new(viewport.1, inset).top_for_height(base_h);
    assert!(
        (base_x - expected_x).abs() <= 1.0 && (base_y - expected_y).abs() <= 1.0,
        "open rect ({base_x}, {base_y}) must be centered at ({expected_x}, {expected_y}) for {viewport:?}@{scale}"
    );
    panel.cpu_runtime_mut().update_state(|s, _| {
        s.pin_item("apps.item-06");
        true
    });
    panel.step_frame(FRAME, &dispatcher).expect("6 pins");
    assert_top_anchored(&panel, base, "5->6 pins");

    step_query_sequence(&mut panel, &dispatcher, base);
    step_conflict_cycle(&mut panel, &dispatcher, &rx, base);
}

#[test]
fn panel_top_and_query_y_stay_constant_across_shelf_search_and_conflicts() {
    verify_fixed_top_edge((1440.0, 900.0), 1.0, true);
    verify_fixed_top_edge((1440.0, 900.0), 1.5, true);
    verify_fixed_top_edge((1440.0, 900.0), 1.0, false);
    verify_fixed_top_edge((1024.0, 360.0), 1.0, true);
}

#[test]
fn panel_anchor_top_centers_vertically_on_normal_short_and_scaled_viewports() {
    let cases = [
        ((1920.0, 1080.0), 30.0, 5, 1.0),
        ((1920.0, 1080.0), 30.0, 10, 1.0),
        ((1440.0, 900.0), 30.0, 5, 1.5),
        ((1024.0, 360.0), 0.0, 5, 1.0),
        ((1024.0, 320.0), 30.0, 10, 1.0),
    ];
    for ((vw, vh), inset, pins, scale) in cases {
        let snap = many_apps_snapshot(pins, 12);
        let mut state = StartMenuState::from_snapshot(&snap);
        state.bar_top_inset = inset;
        state.set_viewport((vw, vh));
        state.on_show();

        let mut panel = StartMenu::from_state(state)
            .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
            .into_rune_panel()
            .expect("panel");
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        panel.set_viewport((vw, vh), scale);
        panel.set_visible(true);
        panel.step_frame(FRAME, &dispatcher).expect("open frame");

        let rect = panel
            .cpu_runtime()
            .runtime()
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("startmenu-panel"))
            .expect("panel rect")
            .rect;
        let expected_x = (vw - rect[2]) * 0.5;
        let anchor = PanelAnchor::new(vh, inset);
        let expected_y = anchor.top_for_height(rect[3]);
        assert!(
            (rect[0] - expected_x).abs() <= 1.0 && (rect[1] - expected_y).abs() <= 1.0,
            "({vw}x{vh}@{scale}, inset={inset}, pins={pins}): rect={rect:?}, expected=({expected_x}, {expected_y})"
        );
        let usable_bottom = vh - PANEL_BOTTOM_MARGIN;
        if rect[3] <= usable_bottom - inset {
            let top_gap = rect[1] - inset;
            let bottom_gap = usable_bottom - (rect[1] + rect[3]);
            assert!(
                (top_gap - bottom_gap).abs() <= 2.0,
                "({vw}x{vh}@{scale}, inset={inset}, pins={pins}): top_gap={top_gap}, bottom_gap={bottom_gap}"
            );
        }
        assert!(
            rect[1] >= inset - 0.5,
            "panel top must not intrude into top inset: {rect:?}, inset={inset}"
        );
        let max_h = anchor.max_height_from(rect[1]);
        assert!(
            rect[3] <= max_h + 1.0,
            "panel height {} exceeds anchor max {max_h}",
            rect[3]
        );
    }

    assert_eq!(
        panel_anchor_top(1080.0, 30.0),
        30.0 + ((1080.0 - 30.0 - PANEL_BOTTOM_MARGIN - SHELF_TWO_ROW_HEIGHT) * 0.5).round()
    );
    assert_eq!(panel_anchor_top(320.0, 30.0), 30.0);
}

#[test]
fn search_never_shrinks_below_home_footprint_and_drops_stale_registry_results() {
    let snap = many_apps_snapshot(6, 12);
    let mut state = StartMenuState::from_snapshot(&snap);
    let home_6_h = state.desired_panel_height(1080.0);
    assert!((home_6_h - SHELF_TWO_ROW_HEIGHT).abs() < 0.5);

    state.set_query("Item 01");
    assert_eq!(state.search_rows.len(), 1);
    assert!(
        state.desired_panel_height(1080.0) >= home_6_h,
        "1-row search must not shrink below 2-row home footprint"
    );

    state.set_query("zzzz-no-match");
    assert!(state.search_rows.is_empty());
    assert!(
        state.desired_panel_height(1080.0) >= home_6_h,
        "0-row search must not shrink below 2-row home footprint"
    );

    // Late results from stale registry generation are dropped
    let old_reg_gen = state.provider_registry.generation();
    state.set_query("Item");
    state.set_provider_registry(ProviderRegistry::default_built_in());
    let new_reg_gen = state.provider_registry.generation();
    assert_ne!(
        new_reg_gen, old_reg_gen,
        "replacement registry must allocate a distinct generation"
    );
    let query_gen = state.query_generation;
    let applied =
        state.apply_provider_results_for_registry(crate::start_menu::state::ProviderResultBatch {
            registry_generation: old_reg_gen,
            query_generation: query_gen,
            query: "Item",
            rows: vec![DisplayRow {
                provider_id: "stale".to_owned(),
                item_id: "stale.1".to_owned(),
                kind: MenuKind::Action,
                badge: AppBadge::None,
                icon: "search".to_owned(),
                app_icon: String::new(),
                icon_path: None,
                app_id: String::new(),
                label: "Stale".to_owned(),
                original_label: "Stale".to_owned(),
                icon_override: None,
                color_override: None,
                target: String::new(),
                detail: String::new(),
                path: String::new(),
                child_count: 0,
                action_kind: LauncherActionKind::None,
                pinned: false,
                score: 0,
                section: RowSection::Extension,
                match_ranges: Vec::new(),
                detail_match_ranges: Vec::new(),
                last_launched: None,
            }],
        });
    assert!(!applied, "stale registry generation must be dropped");
}

#[test]
fn search_with_active_conflict_banner_does_not_shrink_below_home_footprint() {
    let snap = many_apps_snapshot(6, 12);
    let mut state = StartMenuState::from_snapshot(&snap);
    let mut conflicting = ProviderRegistry::default_built_in();
    conflicting.register(Arc::new(DummyPrefixProvider {
        id: "user.conflict-a",
        prefix: "@",
        priority: 10,
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    conflicting.register(Arc::new(DummyPrefixProvider {
        id: "user.conflict-b",
        prefix: "@",
        priority: 20,
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    state.set_provider_registry(conflicting);
    assert!(
        state.active_conflict_banner().is_some(),
        "expected conflict banner on Home"
    );
    let home_with_conflict = state.desired_panel_height(1080.0);
    assert!(
        home_with_conflict > SHELF_TWO_ROW_HEIGHT,
        "Home height with conflict banner ({home_with_conflict}) must exceed bare 2-row shelf ({SHELF_TWO_ROW_HEIGHT})"
    );

    state.set_query("Item 01");
    assert_eq!(state.search_rows.len(), 1);
    let search_h = state.desired_panel_height(1080.0);
    assert!(
        search_h >= home_with_conflict,
        "short search ({search_h}) must not shrink below Home+conflict footprint ({home_with_conflict})"
    );
}

fn mock_search_row(provider_id: &str, item_id: &str, label: &str, score: i64) -> DisplayRow {
    DisplayRow {
        provider_id: provider_id.to_owned(),
        item_id: item_id.to_owned(),
        kind: MenuKind::Action,
        badge: AppBadge::None,
        icon: "search".to_owned(),
        app_icon: String::new(),
        icon_path: None,
        app_id: String::new(),
        label: label.to_owned(),
        original_label: label.to_owned(),
        icon_override: None,
        color_override: None,
        target: String::new(),
        detail: String::new(),
        path: String::new(),
        child_count: 0,
        action_kind: LauncherActionKind::None,
        pinned: false,
        score,
        section: RowSection::Main,
        match_ranges: Vec::new(),
        detail_match_ranges: Vec::new(),
        last_launched: None,
    }
}

#[test]
fn eight_visible_rows_fit_without_clipping_and_scroll_beyond_eight_and_on_short_viewport() {
    let snap = many_apps_snapshot(5, 14);
    let mut state = StartMenuState::from_snapshot(&snap);
    state.set_query("Item");
    assert!(state.search_rows.len() >= 14);

    let full_h = state.desired_panel_height(1080.0);
    let expected_8 = 4.0
        + SHELF_HEADER_HEIGHT
        + (SEARCH_MAX_VISIBLE_ROWS as f32 * SEARCH_ROW_HEIGHT)
        + ((SEARCH_MAX_VISIBLE_ROWS - 1) as f32 * SEARCH_ROW_GAP)
        + 16.0
        + SHELF_FOOTER_HEIGHT;
    assert!(
        (full_h - expected_8).abs() <= 1.0,
        "expected 8-row height ~{expected_8}, got {full_h}"
    );

    let short_h = state.desired_panel_height(320.0);
    assert!(
        short_h <= max_panel_height_for_viewport(320.0, state.effective_top_inset()),
        "short viewport must constrain panel height"
    );

    let mut panel = StartMenu::from_state(state)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("panel");
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.set_viewport((1440.0, 320.0), 1.0);
    panel.set_visible(true);
    panel.step_frame(FRAME, &dispatcher).expect("short frame");

    let elements = panel.cpu_runtime().runtime().elements();
    let panel_rect = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("startmenu-panel"))
        .expect("panel rect")
        .rect;
    let query_rect = elements
        .iter()
        .find(|e| e.key.as_deref() == Some(QUERY_FIELD_KEY))
        .expect("query rect")
        .rect;
    let list_rect = elements
        .iter()
        .find(|e| e.key.as_deref() == Some(LIST_VIEWPORT_KEY))
        .expect("list viewport rect")
        .rect;
    assert!(query_rect[1] >= panel_rect[1]);
    assert!(list_rect[1] + list_rect[3] <= panel_rect[1] + panel_rect[3] + 1.0);
}

#[test]
fn clicking_conflict_manage_button_dispatches_open_launcher_settings() {
    let snap = many_apps_snapshot(5, 8);
    let mut state = StartMenuState::from_snapshot(&snap);
    let mut conflicting = ProviderRegistry::default_built_in();
    conflicting.register(Arc::new(DummyPrefixProvider {
        id: "user.a",
        prefix: "@",
        priority: 1,
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    conflicting.register(Arc::new(DummyPrefixProvider {
        id: "user.b",
        prefix: "@",
        priority: 2,
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    state.set_provider_registry(conflicting);
    state.set_query("@Docs");

    let mut panel = StartMenu::from_state(state)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("panel");
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.set_viewport((1440.0, 900.0), 1.0);
    panel.set_visible(true);
    panel.step_frame(FRAME, &dispatcher).expect("frame");

    let btn = panel
        .cpu_runtime()
        .runtime()
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some("startmenu-conflict-manage-btn"))
        .expect("manage button")
        .rect;
    click(&mut panel, (btn[0] + btn[2] * 0.5, btn[1] + btn[3] * 0.5));
    let _ = panel.step_frame(FRAME, &dispatcher);
    let opened = rx
        .try_iter()
        .any(|a| matches!(a, ShellAction::OpenSettings(Some(ref page)) if page == "launcher"));
    assert!(
        opened,
        "Manage button must dispatch OpenSettings(\"launcher\")"
    );
}

fn apply_test_batch(
    panel: &mut RunePanelComponent<StartMenuState>,
    (reg_gen, q_gen): (u64, u64),
    rows: Vec<DisplayRow>,
) -> bool {
    panel.cpu_runtime_mut().update_state(|s, _| {
        s.apply_provider_results_for_registry(crate::start_menu::state::ProviderResultBatch {
            registry_generation: reg_gen,
            query_generation: q_gen,
            query: "Item",
            rows,
        })
    })
}

#[test]
fn stable_id_selection_survives_reordered_provider_batches_and_keyboard_nav() {
    let snap = many_apps_snapshot(5, 8);
    let mut state = StartMenuState::from_snapshot(&snap);
    state.set_query("Item");

    let mut panel = StartMenu::from_state(state)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("panel");
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.set_viewport((1440.0, 900.0), 1.0);
    panel.set_visible(true);
    panel.step_frame(FRAME, &dispatcher).expect("frame");

    let gens = {
        let s = &panel.cpu_runtime().runtime().state;
        (s.provider_registry.generation(), s.query_generation)
    };
    let batch1 = vec![
        mock_search_row("prov", "id.alpha", "Alpha", 10),
        mock_search_row("prov", "id.bravo", "Bravo", 20),
        mock_search_row("prov", "id.charlie", "Charlie", 30),
    ];
    assert!(apply_test_batch(&mut panel, gens, batch1));
    panel.step_frame(FRAME, &dispatcher).expect("batch 1");

    // First Down restores selection onto id.alpha; second Down moves to id.bravo.
    let down = KeyEvent {
        key: rune::Key::Down,
        mods: rune::Mods::default(),
    };
    send_key(&mut panel, down.clone(), &dispatcher);
    send_key(&mut panel, down, &dispatcher);
    assert_eq!(
        panel
            .cpu_runtime()
            .runtime()
            .state
            .selected_search_row()
            .expect("selected row before reorder")
            .row
            .item_id,
        "id.bravo"
    );

    let batch2 = vec![
        mock_search_row("prov", "id.charlie", "Charlie", 5),
        mock_search_row("prov", "id.alpha", "Alpha", 10),
        mock_search_row("prov", "id.bravo", "Bravo", 20),
    ];
    assert!(apply_test_batch(&mut panel, gens, batch2));
    let st = &panel.cpu_runtime().runtime().state;
    assert_eq!(
        st.selected_search_row()
            .expect("selected row after reorder")
            .row
            .item_id,
        "id.bravo"
    );
    assert_eq!(st.search_selected, 2);
}

#[test]
fn desired_panel_height_scales_banners_calculator_and_command_headers() {
    let snap = many_apps_snapshot(5, 8);
    let mut state = StartMenuState::from_snapshot(&snap);
    state.set_query("= 2+2");
    let calc_1 = state.desired_panel_height_for_scale(1080.0, 1.0);
    let calc_15 = state.desired_panel_height_for_scale(1080.0, 1.5);
    assert!(
        calc_15 > calc_1 + 30.0,
        "calculator panel height must scale with font_scale: 1.0={calc_1}, 1.5={calc_15}"
    );

    state.set_query("> ls");
    let cmd_1 = state.desired_panel_height_for_scale(1080.0, 1.0);
    let cmd_15 = state.desired_panel_height_for_scale(1080.0, 1.5);
    assert!(
        cmd_15 > cmd_1,
        "command-mode height must scale with font_scale: 1.0={cmd_1}, 1.5={cmd_15}"
    );

    let mut conflicting = ProviderRegistry::default_built_in();
    conflicting.register(Arc::new(DummyPrefixProvider {
        id: "user.a",
        prefix: "@",
        priority: 1,
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    conflicting.register(Arc::new(DummyPrefixProvider {
        id: "user.b",
        prefix: "@",
        priority: 2,
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    state.set_provider_registry(conflicting);
    state.set_query("@Docs");
    let conf_1 = state.desired_panel_height_for_scale(1080.0, 1.0);
    let conf_15 = state.desired_panel_height_for_scale(1080.0, 1.5);
    assert!(
        conf_15 - conf_1 > 20.0,
        "conflict banner height must scale with font_scale: 1.0={conf_1}, 1.5={conf_15}"
    );
}

#[test]
fn enter_does_not_activate_stale_search_rows_while_async_query_or_reload_is_pending() {
    let snap = many_apps_snapshot(5, 8);
    let mut state = StartMenuState::from_snapshot(&snap);
    state.set_query("Item 01");
    assert_eq!(state.search_rows.len(), 1);

    let mut async_reg = ProviderRegistry::default_built_in();
    async_reg.register(Arc::new(DummyAsyncProvider {
        id: "user.async",
        prefix: "async:",
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    state.set_provider_registry(async_reg);
    let old_row_count = state.search_rows.len();
    assert_eq!(old_row_count, 1, "previous rows remain visible in transit");

    state.activate_selected(None);
    assert!(
        state.take_actions().is_empty(),
        "Enter must not activate stale rows after registry reload while async search is pending"
    );

    let reg_gen = state.provider_registry.generation();
    let query_gen = state.query_generation;
    let mut row = mock_search_row("prov", "apps.item-02", "Item 02", 0);
    row.action_kind = LauncherActionKind::LaunchApp {
        app_id: "item-02".to_owned(),
        exec: "item-02".to_owned(),
        terminal: false,
    };
    assert!(state.apply_provider_results_for_registry(
        crate::start_menu::state::ProviderResultBatch {
            registry_generation: reg_gen,
            query_generation: query_gen,
            query: "Item 01",
            rows: vec![row],
        }
    ));

    state.set_query("Item 02");
    state.activate_selected(None);
    assert!(
        state.take_actions().is_empty(),
        "Enter must not activate stale rows while a new async query is pending"
    );

    let new_query_gen = state.query_generation;
    let mut fresh_row = mock_search_row("prov", "apps.item-02", "Item 02", 0);
    fresh_row.action_kind = LauncherActionKind::LaunchApp {
        app_id: "item-02".to_owned(),
        exec: "item-02".to_owned(),
        terminal: false,
    };
    assert!(state.apply_provider_results_for_registry(
        crate::start_menu::state::ProviderResultBatch {
            registry_generation: reg_gen,
            query_generation: new_query_gen,
            query: "Item 02",
            rows: vec![fresh_row],
        }
    ));

    state.activate_selected(None);
    assert!(
        !state.take_actions().is_empty(),
        "Enter must activate once matching (registry_generation, query_generation) arrives"
    );
}

struct AsyncDynamicConflictProvider {
    id: &'static str,
    predicate: &'static str,
}

impl SearchProvider for AsyncDynamicConflictProvider {
    fn id(&self) -> &str {
        self.id
    }

    fn is_async(&self) -> bool {
        true
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.trimmed_query.starts_with("ambig")
    }

    fn is_exclusive(&self, ctx: &SearchContext<'_>) -> bool {
        self.handles_query(ctx)
    }

    fn dynamic_predicate(&self, ctx: &SearchContext<'_>) -> Option<NormalizedPredicate> {
        self.handles_query(ctx)
            .then(|| NormalizedPredicate::named(self.predicate).expect("valid named"))
    }

    fn query(&self, _ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        Vec::new()
    }
}

fn wait_for_async_search(state: &mut StartMenuState) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if state.poll_async_search() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("timed out waiting for async search worker");
}

fn count_conflict_reports(state: &mut StartMenuState) -> usize {
    state
        .take_actions()
        .into_iter()
        .filter(is_conflict_report)
        .count()
}

#[test]
fn async_dynamic_conflict_emits_notification_once_across_keystrokes() {
    let snap = many_apps_snapshot(5, 8);
    let mut reg = ProviderRegistry::default_built_in();
    reg.register(Arc::new(AsyncDynamicConflictProvider {
        id: "user.dyn-a",
        predicate: "dyn.ambig",
    }));
    reg.register(Arc::new(AsyncDynamicConflictProvider {
        id: "user.dyn-b",
        predicate: "dyn.ambig",
    }));

    let mut state = StartMenuState::from_snapshot(&snap).with_provider_registry(reg);
    let mut reported = 0usize;

    for q in ["ambig", "ambig1", "ambig12"] {
        state.set_query(q);
        reported += count_conflict_reports(&mut state);
        wait_for_async_search(&mut state);
        assert!(
            state.active_conflict_banner().is_some(),
            "dynamic conflict banner should stay active for `{q}`"
        );
        reported += count_conflict_reports(&mut state);
    }

    let mut refreshed = snap;
    let mut launcher = (*refreshed.launcher).clone();
    launcher
        .open_windows
        .push(kylver_services::launcher::OpenWindowEntry {
            window_id: 99,
            app_id: "foot".to_owned(),
            title: "Extra".to_owned(),
            workspace_id: 1,
            focused: false,
            floating: false,
            fullscreen: false,
            icon_name: None,
            icon_path: None,
        });
    refreshed.launcher = Arc::new(launcher);
    refreshed
        .slices
        .bump(kylver_services::ServiceSlice::Launcher);
    state.apply_context(&context(refreshed, true));
    reported += count_conflict_reports(&mut state);
    assert!(
        state.active_conflict_banner().is_some(),
        "apply_context must preserve active async dynamic conflict"
    );

    assert_eq!(
        reported, 1,
        "ReportLauncherDiagnostics conflict must fire only once across consecutive keystrokes"
    );

    state.clear_query(None);
    assert!(
        state.active_conflict_banner().is_none(),
        "clearing the query should clear dynamic conflict diagnostics"
    );
}

#[test]
fn apply_context_after_async_search_completion_does_not_redispatch() {
    let snap = many_apps_snapshot(5, 8);
    let calls = Arc::new(AtomicUsize::new(0));
    let mut reg = ProviderRegistry::default_built_in();
    reg.register(Arc::new(DummyAsyncProvider {
        id: "user.async-count",
        prefix: "?",
        calls: Arc::clone(&calls),
    }));

    let mut state = StartMenuState::from_snapshot(&snap).with_provider_registry(reg);
    state.apply_context(&context(snap.clone(), true));
    state.set_query("?hello");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while calls.load(Ordering::Relaxed) == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    let mut applied = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !applied && std::time::Instant::now() < deadline {
        applied = state.apply_context(&context(snap.clone(), true));
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(
        applied,
        "expected completed async search to trigger redraw once"
    );

    let mut theme_snap = snap.clone();
    theme_snap.slices.bump(kylver_services::ServiceSlice::Theme);
    let _ = state.apply_context(&context(theme_snap.clone(), true));
    let second = state.apply_context(&context(theme_snap, true));
    assert!(
        !second,
        "subsequent unchanged apply_context must not redraw"
    );

    std::thread::sleep(std::time::Duration::from_millis(30));
    assert_eq!(
        calls.load(Ordering::Relaxed),
        1,
        "apply_context must not re-dispatch async search after completion"
    );
}

struct ScopeEchoAsyncProvider {
    calls: Arc<AtomicUsize>,
}

impl SearchProvider for ScopeEchoAsyncProvider {
    fn id(&self) -> &str {
        "user.scope-echo"
    }

    fn is_async(&self) -> bool {
        true
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.trimmed_query.starts_with("scope:")
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let mut row = mock_search_row(
            self.id(),
            &format!("echo.{}", ctx.active_menu),
            &format!("scope={}", ctx.active_menu),
            0,
        );
        row.action_kind = LauncherActionKind::LaunchApp {
            app_id: format!("app-{}", ctx.active_menu),
            exec: "echo".to_owned(),
            terminal: false,
        };
        vec![row]
    }
}

#[test]
fn search_everywhere_bumps_generation_and_refreshes_async_provider() {
    let snap = many_apps_snapshot(5, 8);
    let calls = Arc::new(AtomicUsize::new(0));
    let mut reg = ProviderRegistry::default_built_in();
    reg.register(Arc::new(ScopeEchoAsyncProvider {
        calls: Arc::clone(&calls),
    }));

    let mut state = StartMenuState::from_snapshot(&snap).with_provider_registry(reg);
    state.apply_context(&context(snap, true));
    state.open_all_apps(None);
    state.set_query("scope:item");
    wait_for_async_search(&mut state);
    assert_eq!(state.search_rows[0].row.item_id, "echo.apps");
    let reg_gen = state.provider_registry.generation();
    let scoped_gen = state.query_generation;

    assert!(state.search_everywhere(None));
    assert_ne!(
        state.query_generation, scoped_gen,
        "search_everywhere must bump query_generation"
    );
    state.activate_selected(None);
    assert!(
        state.take_actions().is_empty(),
        "Enter must not activate stale scoped rows while root async search is pending"
    );

    let stale_row = mock_search_row("user.scope-echo", "echo.stale", "stale", 0);
    assert!(
        !state.apply_provider_results_for_registry(crate::start_menu::state::ProviderResultBatch {
            registry_generation: reg_gen,
            query_generation: scoped_gen,
            query: "scope:item",
            rows: vec![stale_row],
        }),
        "in-flight scoped response must be rejected after search_everywhere"
    );

    wait_for_async_search(&mut state);
    assert_eq!(
        state.search_rows[0].row.item_id, "echo.root",
        "search_everywhere must dispatch and apply a fresh root async search"
    );
    state.activate_selected(None);
    assert!(
        !state.take_actions().is_empty(),
        "fresh root result must be activatable"
    );
}

fn start_async_invalidation_state() -> (ShellSnapshot, StartMenuState, u64, u64) {
    let snap = many_apps_snapshot(5, 8);
    let mut reg = ProviderRegistry::default_built_in();
    reg.register(Arc::new(DummyAsyncProvider {
        id: "user.async-inv",
        prefix: "?",
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    let mut state = StartMenuState::from_snapshot(&snap).with_provider_registry(reg);
    state.apply_context(&context(snap.clone(), true));
    state.set_query("?hello");
    let reg_gen = state.provider_registry.generation();
    let query_gen = state.query_generation;
    (snap, state, reg_gen, query_gen)
}

fn launchable_row(item_id: &str, label: &str) -> DisplayRow {
    let mut row = mock_search_row("prov", item_id, label, 0);
    row.action_kind = LauncherActionKind::LaunchApp {
        app_id: item_id.to_owned(),
        exec: item_id.to_owned(),
        terminal: false,
    };
    row
}

fn assert_stale_batch_rejected(
    state: &mut StartMenuState,
    reg_gen: u64,
    stale_gen: u64,
    label: &str,
) {
    state.activate_selected(None);
    assert!(
        state.take_actions().is_empty(),
        "Enter must not activate stale rows after {label}"
    );
    assert!(
        !state.apply_provider_results_for_registry(crate::start_menu::state::ProviderResultBatch {
            registry_generation: reg_gen,
            query_generation: stale_gen,
            query: "?hello",
            rows: vec![launchable_row("stale", "stale")],
        }),
        "stale async batch must be rejected after {label}"
    );
}

#[test]
fn sync_config_invalidates_inflight_async_search() {
    let (snap, mut state, reg_gen, old_gen) = start_async_invalidation_state();
    let mut cfg_snap = snap;
    cfg_snap.config.launcher.enable_calculator = false;
    cfg_snap.slices.bump(kylver_services::ServiceSlice::Config);
    state.apply_context(&context(cfg_snap, true));
    assert_ne!(
        state.query_generation, old_gen,
        "search_config_changed must bump query_generation"
    );
    assert_stale_batch_rejected(&mut state, reg_gen, old_gen, "sync_config");
}

#[test]
fn sync_launcher_invalidates_inflight_async_search() {
    let (snap, mut state, reg_gen, old_gen) = start_async_invalidation_state();
    assert!(state.apply_provider_results_for_registry(
        crate::start_menu::state::ProviderResultBatch {
            registry_generation: reg_gen,
            query_generation: old_gen,
            query: "?hello",
            rows: vec![launchable_row("apps.item-01", "Item 01")],
        }
    ));
    let mut launcher_snap = snap;
    let mut launcher = (*launcher_snap.launcher).clone();
    launcher.open_windows.push(OpenWindowEntry {
        window_id: 123,
        app_id: "foot".to_owned(),
        title: "New Window".to_owned(),
        workspace_id: 1,
        focused: false,
        floating: false,
        fullscreen: false,
        icon_name: None,
        icon_path: None,
    });
    launcher_snap.launcher = Arc::new(launcher);
    launcher_snap
        .slices
        .bump(kylver_services::ServiceSlice::Launcher);
    state.apply_context(&context(launcher_snap, true));
    assert_ne!(
        state.query_generation, old_gen,
        "sync_launcher must bump query_generation while searching"
    );
    assert_stale_batch_rejected(&mut state, reg_gen, old_gen, "sync_launcher");
}

#[test]
fn apply_app_override_result_invalidates_inflight_async_search() {
    let (_snap, mut state, reg_gen, old_gen) = start_async_invalidation_state();
    assert!(state.apply_provider_results_for_registry(
        crate::start_menu::state::ProviderResultBatch {
            registry_generation: reg_gen,
            query_generation: old_gen,
            query: "?hello",
            rows: vec![launchable_row("apps.item-01", "Item 01")],
        }
    ));
    let payload = crate::start_menu::state::AppOverrideResultPayload {
        ok: true,
        desktop_id: "item-01".to_owned(),
        generation: None,
        error: None,
        overrides: Some(kylver_services::launcher::AppOverrideStore::default()),
    };
    state.apply_app_override_result(&payload, None);
    assert_ne!(
        state.query_generation, old_gen,
        "apply_app_override_result must bump query_generation while searching"
    );
    assert_stale_batch_rejected(&mut state, reg_gen, old_gen, "apply_app_override_result");
}
