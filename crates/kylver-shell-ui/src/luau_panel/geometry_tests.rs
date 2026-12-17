// SPDX-License-Identifier: MIT

use super::tests::load_panels;
use super::*;
use kylver_services::ServiceHub;
use tempfile::TempDir;

fn panel_rows(tmp: &TempDir, rows: u32) -> ExtensionManager {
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
    std::fs::write(
        ext_dir.join("init.luau"),
        format!(r#"
local ext = {{}}
function ext.render_panel(_state, _ctx)
    local rows = {{}}
    for i = 1, {rows} do
        table.insert(rows, ui.row({{ height = 24 }}, {{ ui.text("Width " .. tostring(_ctx.width)) }}))
    end
    return ui.col({{ gap = 4 }}, rows)
end
return ext
"#),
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
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.config.bar.position = bar_edge;
    let spec = panel_spec(card_anchor, viewport, bar_edge, 30.0);
    let ctx = SurfaceContext::new(
        LUAU_PANEL_SURFACE_ID,
        Arc::new(snap),
        None,
        ctx_logical_size,
        1.0,
        true,
    );
    card_rect(&mut panel_runtime(40, ctx, viewport, spec))
}

#[test]
fn review_floating_card_tracks_mounted_output_and_live_bar() {
    use kylver_shell_core::BarEdge;
    let mut rt = floating_card(40, (800.0, 600.0), 1.5);
    let [x, _, w, _] = card_rect(&mut rt);
    assert_eq!(x + w, 800.0 - 32.0 - 64.0 - 8.0);
    for margin in [8.0, 32.0] {
        let _ = rt.update_if(|host, _| {
            let bar = &mut Arc::make_mut(&mut host.ctx.snapshot).config.bar;
            bar.position = BarEdge::Bottom;
            bar.floating_margin_y = margin;
            true
        });
        let [_, y, _, h] = card_rect(&mut rt);
        assert_eq!(y + h, 600.0 - 30.0 - margin - 8.0);
    }
}

#[test]
fn review_floating_narrow_card_and_short_bottom_card_fit() {
    let mut rt = floating_card(1, (320.0, 600.0), 2.0);
    let [x, _, w, _] = card_rect(&mut rt);
    assert_eq!((x, w), (8.0, 208.0));
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.text.as_deref() == Some("Width 178"))
    );
    let _ = rt.update_if(|host, _| {
        Arc::make_mut(&mut host.ctx.snapshot).config.bar.position =
            kylver_shell_core::BarEdge::Bottom;
        true
    });
    let [_, y, _, h] = card_rect(&mut rt);
    assert!(h < 100.0);
    assert_eq!(y + h, 600.0 - 30.0 - 8.0 - 8.0);
}

fn card_rect(rt: &mut rune::Runtime<ComponentHost>) -> [f32; 4] {
    rt.frame(0.016);
    rt.elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("luau-panel-card:test.tall"))
        .expect("rendered card")
        .rect
}

fn floating_card(rows: u32, size: (f32, f32), scale: f32) -> rune::Runtime<ComponentHost> {
    use kylver_shell_core::{BarEdge, OutputInfo};
    let mut snap = ServiceHub::offline().snapshot();
    snap.config.bar.position = BarEdge::Right;
    snap.config.bar.floating = true;
    snap.config.bar.floating_margin_x = 64.0;
    snap.config.bar.floating_margin_y = 8.0;
    let mut spec = panel_spec(
        LogicalRect::from_array([2464.0, 1320.0, 32.0, 32.0]),
        (2560.0, 1440.0),
        BarEdge::Right,
        96.0,
    );
    spec.monitor_global_id = Some(1);
    let output = OutputInfo::new(2, "DP-2", size.0, size.1, scale, 60_000);
    let ctx = SurfaceContext::new(
        LUAU_PANEL_SURFACE_ID,
        Arc::new(snap),
        Some(output),
        size,
        scale,
        true,
    );
    panel_runtime(rows, ctx, size, spec)
}

fn panel_spec(
    anchor_rect: LogicalRect,
    monitor_size: (f32, f32),
    bar_edge: kylver_shell_core::BarEdge,
    bar_thickness: f32,
) -> PopupCardSpec {
    PopupCardSpec {
        panel_id: LUAU_PANEL_SURFACE_ID.into(),
        owner_id: "test.tall".into(),
        section: kylver_shell_core::BarSection::Right,
        anchor_rect,
        size: (360.0, 420.0),
        max_height: None,
        bar_edge,
        bar_thickness,
        gaps_out: 8.0,
        monitor_size,
        monitor_global_id: None,
        outside_click_dismiss: true,
    }
}

fn panel_runtime(
    rows: u32,
    ctx: SurfaceContext,
    size: (f32, f32),
    spec: PopupCardSpec,
) -> rune::Runtime<ComponentHost> {
    let tmp = TempDir::new().expect("tempdir");
    let mgr = Arc::new(Mutex::new(panel_rows(&tmp, rows)));
    let mut popups = PopupCoordinator::new();
    let _ = popups.request_popout(PopoutKind::Card(spec), false, Instant::now());
    let scale = ctx.scale;
    let dispatcher = ShellDispatcher::noop();
    let surface = LuauPanelSurface::new(
        mgr,
        Arc::new(Mutex::new(popups)),
        Arc::default(),
        dispatcher.clone(),
    );
    let host = ComponentHost::new(Box::new(surface), ctx, dispatcher);
    rune::Runtime::new(
        host,
        |host, cx| host.component.view(&host.ctx, cx),
        size,
        rune::Env::new(true, scale),
    )
}

#[test]
fn floating_bottom_popup_uses_cutout_and_margin_once() {
    use kylver_shell_core::BarEdge;

    let mut snap = ServiceHub::offline().snapshot();
    snap.config.bar.position = BarEdge::Bottom;
    snap.config.bar.floating = true;
    snap.config.bar.floating_margin_y = 12.0;
    let ctx = SurfaceContext::new("popup", Arc::new(snap), None, (1440.0, 900.0), 1.0, true);
    let clearance = 40.0 + 12.0;
    let rect = LogicalRect::from_array([500.0, 420.0, 360.0, 420.0]);
    let layout = PanelLayout::new(&ctx, rect, BarEdge::Bottom, clearance);
    assert_eq!(
        layout.card_y + layout.available_outer_height,
        900.0 - clearance - 8.0
    );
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
