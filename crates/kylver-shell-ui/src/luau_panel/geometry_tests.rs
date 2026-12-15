use super::tests::load_panels;
use super::*;
use kylver_services::ServiceHub;
use tempfile::TempDir;

fn tall_panel(tmp: &TempDir) -> ExtensionManager {
    let ext_dir = tmp.path().join("tall-panel");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.tall"
name = "Tall Panel"
version = "0.1.0"
kinds = ["panel"]
"#,
    )
    .expect("manifest");
    // Render 40 rows (~1000px natural height) to exercise strict height clamping.
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local ext = {}
function ext.render_panel(_state, _ctx)
    local rows = {}
    for i = 1, 40 do
        table.insert(rows, ui.row({ height = 24 }, { ui.text("Row " .. tostring(i)) }))
    end
    return ui.col({ gap = 4 }, rows)
end
return ext
"#,
    )
    .expect("script");

    load_panels(tmp)
}
fn render_tall_panel_card_rect(
    viewport: (f32, f32),
    ctx_logical_size: (f32, f32),
    bar_edge: kylver_shell_core::BarEdge,
    card_anchor: LogicalRect,
) -> [f32; 4] {
    let tmp = TempDir::new().expect("tempdir");
    let mgr = tall_panel(&tmp);

    let mgr = Arc::new(Mutex::new(mgr));
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let dispatcher = ShellDispatcher::noop();

    {
        let mut p = popups.lock().expect("popups lock");
        let spec = PopupCardSpec {
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            owner_id: "test.tall".to_owned(),
            section: kylver_shell_core::BarSection::Right,
            anchor_rect: card_anchor,
            size: (360.0, 420.0),
            max_height: None,
            bar_edge,
            bar_thickness: 30.0,
            gaps_out: 8.0,
            monitor_size: viewport,
            monitor_global_id: None,
            outside_click_dismiss: true,
        };
        let _ = p.request_popout(PopoutKind::Card(spec), false, Instant::now());
    }

    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.config.bar.position = bar_edge;
    let ctx = SurfaceContext::new(
        LUAU_PANEL_SURFACE_ID,
        Arc::new(snap),
        None,
        ctx_logical_size,
        1.0,
        true,
    );
    let surface = LuauPanelSurface::new(mgr, popups, anchors, dispatcher.clone());
    let host = ComponentHost::new(Box::new(surface), ctx, dispatcher);
    let mut rt = rune::Runtime::new(
        host,
        |host: &ComponentHost, cx: &mut Cx<ComponentHost>| host.component.view(&host.ctx, cx),
        viewport,
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("luau-panel-card:test.tall"))
        .expect("luau-panel-card:test.tall must be laid out")
        .rect
}

#[test]
fn bottom_bar_tall_panel_never_overlaps_bottom_bar() {
    let viewport = (1440.0_f32, 900.0_f32);
    let bar_h = 30.0_f32;
    let (card_y, avail_h, inner_h) =
        compute_panel_vertical_bounds(442.0, viewport.1, kylver_shell_core::BarEdge::Bottom, bar_h);
    assert!(card_y >= 8.0);
    assert!(
        card_y + avail_h <= viewport.1 - bar_h - 8.0 + 0.01,
        "bottom-bar panel must reserve bar_thickness + 8px: card_y={card_y}, avail_h={avail_h}"
    );
    assert_eq!(inner_h, (avail_h - 30.0).max(30.0));

    // End-to-end Rune layout check with a 1000px-tall Luau panel above a bottom bar.
    let card_rect = render_tall_panel_card_rect(
        viewport,
        viewport,
        kylver_shell_core::BarEdge::Bottom,
        LogicalRect::from_array([1200.0, viewport.1 - bar_h, 40.0, bar_h]),
    );
    assert!(
        card_rect[1] >= 0.0 && card_rect[1] + card_rect[3] <= viewport.1 - bar_h - 7.5,
        "rendered tall bottom-bar panel overlapped bottom bar: {card_rect:?}"
    );
}

#[test]
fn tiny_viewport_and_low_card_y_shift_upward_without_overflow() {
    // Low card_y on a tiny 200px viewport must shift upward and never overflow output_h.
    let (card_y, avail_h, inner_h) =
        compute_panel_vertical_bounds(180.0, 200.0, kylver_shell_core::BarEdge::Top, 30.0);
    assert!((8.0..180.0).contains(&card_y));
    assert!(
        card_y + avail_h <= 200.0 - 8.0 + 0.01,
        "tiny viewport panel overflowed: card_y={card_y}, avail_h={avail_h}"
    );
    assert_eq!(inner_h, (avail_h - 30.0).max(30.0));

    // Near-bottom anchor on BarEdge::Bottom must also shift upward and clear bottom bar.
    let (b_y, b_h, _) =
        compute_panel_vertical_bounds(850.0, 900.0, kylver_shell_core::BarEdge::Bottom, 30.0);
    assert!((8.0..850.0).contains(&b_y));
    assert!(b_y + b_h <= 900.0 - 38.0 + 0.01);

    // End-to-end Rune layout check on a tiny 200px viewport.
    let card_rect = render_tall_panel_card_rect(
        (800.0, 200.0),
        (800.0, 200.0),
        kylver_shell_core::BarEdge::Top,
        LogicalRect::from_array([600.0, 170.0, 40.0, 30.0]),
    );
    assert!(
        card_rect[1] >= 0.0 && card_rect[1] + card_rect[3] <= 200.0 - 7.5,
        "tiny viewport rendered panel overflowed: {card_rect:?}"
    );
}

#[test]
fn non_finite_output_height_falls_back_safely() {
    for bad_h in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN, 0.0, -100.0] {
        let (card_y, avail_h, inner_h) =
            compute_panel_vertical_bounds(38.0, bad_h, kylver_shell_core::BarEdge::Top, 30.0);
        assert!(card_y.is_finite() && avail_h.is_finite() && inner_h.is_finite());
        assert!(
            card_y + avail_h <= kylver_shell_core::DEFAULT_OUTPUT_HEIGHT - 8.0 + 0.01,
            "non-finite output height {bad_h} produced invalid bounds: card_y={card_y}, avail_h={avail_h}"
        );
        assert!(inner_h >= 30.0);
    }

    // End-to-end LuauPanelSurface render with non-finite SurfaceContext logical height.
    let card_rect = render_tall_panel_card_rect(
        (1440.0, 900.0),
        (1440.0, f32::NAN),
        kylver_shell_core::BarEdge::Top,
        LogicalRect::from_array([1000.0, 0.0, 40.0, 30.0]),
    );
    assert!(
        card_rect.iter().all(|v| v.is_finite()),
        "panel card rect must remain finite when SurfaceContext height is NaN: {card_rect:?}"
    );
    assert!(
        card_rect[1] + card_rect[3] <= kylver_shell_core::DEFAULT_OUTPUT_HEIGHT - 7.5,
        "fallback height must clamp card within DEFAULT_OUTPUT_HEIGHT: {card_rect:?}"
    );
}
