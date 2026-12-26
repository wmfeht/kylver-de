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

    let notifications: Vec<_> = rx
        .try_iter()
        .filter(|a| matches!(a, ShellAction::NotifyLauncherConflict { .. }))
        .collect();
    assert_eq!(notifications.len(), 1);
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
    let query_gen = state.query_generation;
    state.set_provider_registry(ProviderRegistry::default_built_in());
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
