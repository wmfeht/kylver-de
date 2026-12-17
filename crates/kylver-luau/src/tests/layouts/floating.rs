// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::{DEFAULT_MASTER_RATIO, DecorationStyle, OutputCoreState, OutputId, OutputInsets};

fn second_output(workspace: u32) -> OutputCoreState {
    OutputCoreState {
        id: OutputId(2),
        name: "DP-2".to_owned(),
        logical_rect: Rect::new(1920.0, 0.0, 1920.0, 1080.0),
        scale_120: 120,
        transform: 0,
        insets: OutputInsets::default(),
        active_workspace: workspace,
        prev_workspace: workspace,
        mirror_of: None,
        enabled: true,
    }
}

fn pinned_desktop<'a>(
    layouts: &'a mut Layouts,
    layout_id: &str,
    rect: Rect,
) -> (Desktop<'a>, [WindowId; 3]) {
    let mut desk = layouts.desktop(layout_id, HD);
    let ids = desk.add_windows();
    desk.apply(Action::SetFloatingRect { id: ids[1], rect });
    (desk, ids)
}

fn z_order(desk: &Desktop<'_>, ids: [WindowId; 3]) -> [i32; 3] {
    ids.map(|id| desk.window(id).desired_pose.z_index)
}

#[test]
fn floating_layout_disables_hover_focus_and_unifies_z_order_for_pinned_floating_windows() {
    let mut layouts = Layouts::discover(Some(DEFAULT_FLOATING_LAYOUT_ID));
    let pinned_rect = Rect::new(320.0, 140.0, 500.0, 360.0);
    let (mut desk, ids) = pinned_desktop(&mut layouts, DEFAULT_FLOATING_LAYOUT_ID, pinned_rect);
    let [w1, w2, w3] = ids;
    // Every window in floating mode (both regular and pinned floating) must disable hover focus.
    for id in [w1, w2, w3] {
        let win = desk.window(id);
        assert!(
            !win.desired_pose.hover_focusable,
            "floating layout must emit hover_focusable = false for {id:?}"
        );
        assert_eq!(
            win.desired_pose.decorations,
            DecorationStyle::FloatingTitlebar
        );
    }
    assert_eq!(desk.rect(w2), pinned_rect);

    // Focusing regular w1 must raise w1 strictly above pinned floating w2 and w3.
    desk.apply(Action::FocusWindow { id: w1 });

    let [z1, z2, z3] = z_order(&desk, ids);
    assert!(
        z1 > z2 && z1 > z3,
        "regular focused w1 (z={z1}) must rise above pinned floating w2 (z={z2}) and w3 (z={z3})"
    );

    // Focusing w3 keeps MRU order: w3 > w1 > w2.
    desk.apply(Action::FocusWindow { id: w3 });

    let [z1, z2, z3] = z_order(&desk, ids);
    assert!(
        z3 > z1 && z1 > z2,
        "MRU stack expected z3 ({z3}) > z1 ({z1}) > z2 ({z2})"
    );

    // Focusing pinned floating w2 brings it to top: w2 > w3 > w1.
    desk.apply(Action::FocusWindow { id: w2 });

    let [z1, z2, z3] = z_order(&desk, ids);
    assert!(z2 > z3 && z3 > z1);

    // Hot-reload must preserve exact MRU z-order and hover_focusable = false.
    desk.registry.rescan_and_reload();
    desk.apply(Action::Relayout);
    assert_eq!(desk.window(w1).desired_pose.z_index, z1);
    assert_eq!(desk.window(w2).desired_pose.z_index, z2);
    assert_eq!(desk.window(w3).desired_pose.z_index, z3);
    for id in [w1, w2, w3] {
        assert!(!desk.window(id).desired_pose.hover_focusable);
    }
}

#[test]
fn tiling_layouts_own_pinned_floating_z_index_and_hover_focus() {
    for layout_id in TILING {
        let mut layouts = Layouts::discover(Some(layout_id));
        let pinned_rect = Rect::new(260.0, 120.0, 480.0, 320.0);
        let (mut desk, ids) = pinned_desktop(&mut layouts, layout_id, pinned_rect);
        let [w1, w2, _] = ids;
        desk.apply(Action::FocusWindow { id: w1 });
        assert_pinned_above_tiles(&desk, ids, layout_id, pinned_rect);
        // Switching to floating mode must immediately drop the pinned z-index override and
        // disable hover focus for all windows.
        desk.apply(Action::SetWorkspaceLayout(
            DEFAULT_FLOATING_LAYOUT_ID.to_owned(),
        ));
        desk.apply(Action::FocusWindow { id: w1 });
        let fp1 = &desk.window(w1).desired_pose;
        let fp2 = &desk.window(w2).desired_pose;
        assert!(!fp1.hover_focusable && !fp2.hover_focusable);
        assert!(
            fp1.z_index > fp2.z_index,
            "switching {layout_id} -> floating must let focused w1 (z={}) rise above pinned floating w2 (z={})",
            fp1.z_index,
            fp2.z_index
        );
    }
}

fn assert_pinned_above_tiles(
    desk: &Desktop<'_>,
    [w1, w2, w3]: [WindowId; 3],
    layout_id: &str,
    pinned_rect: Rect,
) {
    let p1 = &desk.window(w1).desired_pose;
    let p2 = &desk.window(w2).desired_pose;
    let p3 = &desk.window(w3).desired_pose;

    assert_pinned_properties(p2, pinned_rect, layout_id);
    assert!(
        p2.z_index > p1.z_index && p2.z_index > p3.z_index,
        "{layout_id} pinned floating w2 (z={}) must sit above tiled w1 (z={}) and w3 (z={})",
        p2.z_index,
        p1.z_index,
        p3.z_index
    );
}

fn assert_pinned_properties(p2: &kylver_core::WindowPose, pinned_rect: Rect, layout_id: &str) {
    assert_eq!(
        p2.rect, pinned_rect,
        "{layout_id} must preserve pinned floating_rect"
    );
    assert_eq!(p2.decorations, DecorationStyle::FloatingTitlebar);
    assert!(
        p2.hover_focusable,
        "{layout_id} pinned floating should be hover_focusable"
    );
}

#[test]
fn all_bundled_layouts_position_floating_windows_accurately_across_non_origin_scaled_and_inset_outputs()
 {
    for layout_id in [
        DEFAULT_SCROLL_LAYOUT_ID,
        DEFAULT_MASTER_LAYOUT_ID,
        DEFAULT_DWINDLE_LAYOUT_ID,
        DEFAULT_FLOATING_LAYOUT_ID,
    ] {
        let mut layouts = Layouts::discover(Some(layout_id));
        let mut desk = layouts.desktop(layout_id, FULL_HD);
        desk.apply(Action::SetOutputInsets {
            output: OutputId(1),
            insets: OutputInsets::new(32, 0, 48, 0),
        });

        let mut out2 = second_output(2);
        desk.apply(Action::OutputAdded(out2.clone()));
        // Primary output with left inset=48: SetFloatingRect must not shift right by +48.
        let [w1] = desk.add_windows();
        let r1 = Rect::new(220.0, 120.0, 440.0, 320.0);
        desk.apply(Action::SetFloatingRect { id: w1, rect: r1 });
        assert_eq!(
            desk.rect(w1),
            r1,
            "{layout_id} must not shift floating window by output 1 left inset"
        );

        // Secondary output at x=1920: SetFloatingRect must land at (2100, 100), not (4020, 100).
        desk.apply(Action::FocusOutput { id: OutputId(2) });

        let [w2, w3] = desk.add_windows();
        let r2 = Rect::new(2100.0, 100.0, 400.0, 300.0);
        desk.apply(Action::SetFloatingRect { id: w2, rect: r2 });
        assert_eq!(
            desk.rect(w2),
            r2,
            "{layout_id} must not double-offset SetFloatingRect on output 2"
        );

        assert_toggle_inside_output(&mut desk, w3, layout_id);
        // Scaled odd-offset output (1200x675 at (2300, 1457), scale 1.6x).
        out2.logical_rect = Rect::new(2300.0, 1457.0, 1200.0, 675.0);
        out2.scale_120 = 192;
        desk.apply(Action::OutputUpdated(out2.clone()));
        let odd_rect = Rect::new(2420.0, 1520.0, 420.0, 300.0);
        desk.apply(Action::SetFloatingRect {
            id: w2,
            rect: odd_rect,
        });
        assert_eq!(
            desk.rect(w2),
            odd_rect,
            "{layout_id} must preserve exact global floating_rect on scaled odd-offset output"
        );

        assert_clamp_and_translate(&mut desk, out2, w2, layout_id);
    }
}

fn assert_toggle_inside_output(desk: &mut Desktop<'_>, w3: WindowId, layout_id: &str) {
    // ToggleFloating on tiled window w3 on output 2 must remain inside output 2.
    desk.apply(Action::ToggleFloating { id: w3 });
    let p3 = desk.rect(w3);
    assert!(
        p3.x >= 1920.0 && p3.x + p3.width <= 3840.0 && p3.y >= 0.0 && p3.y + p3.height <= 1080.0,
        "{layout_id} ToggleFloating on output 2 must land inside [1920..3840]x[0..1080], got {p3:?}"
    );
}

fn assert_clamp_and_translate(
    desk: &mut Desktop<'_>,
    mut out2: OutputCoreState,
    w2: WindowId,
    layout_id: &str,
) {
    // Shrink output 2 to scale 2 (960x540 at x=1920), then move to x=-960: floating window
    // must clamp and translate cleanly inside output 2 on every layout.
    out2.logical_rect = Rect::new(1920.0, 0.0, 1920.0, 1080.0);
    out2.scale_120 = 120;
    desk.apply(Action::OutputUpdated(out2.clone()));
    desk.apply(Action::SetFloatingRect {
        id: w2,
        rect: Rect::new(3300.0, 600.0, 400.0, 300.0),
    });
    out2.logical_rect = Rect::new(1920.0, 0.0, 960.0, 540.0);
    out2.scale_120 = 240;
    desk.apply(Action::OutputUpdated(out2.clone()));
    let p2_shrunk = desk.rect(w2);
    assert_eq!(
        p2_shrunk,
        Rect::new(2480.0, 240.0, 400.0, 300.0),
        "{layout_id} must clamp floating window inside shrunk output 2"
    );

    out2.logical_rect = Rect::new(-960.0, 0.0, 960.0, 540.0);
    desk.apply(Action::OutputUpdated(out2));
    let p2_moved = desk.rect(w2);
    assert_eq!(
        p2_moved,
        Rect::new(-400.0, 240.0, 400.0, 300.0),
        "{layout_id} must translate floating window when output 2 moves to x=-960"
    );
}

#[test]
fn bundled_master_and_dwindle_isolate_split_ratio_per_workspace_and_output() {
    let mut layouts = Layouts::discover(None);
    for layout_id in SPLIT {
        let mut desk = layouts.desktop(layout_id, FULL_HD);
        let [w1, _, _] = desk.add_windows();
        let default_w = desk.rect(w1).width;
        assert_eq!(default_w, 1037.0, "{layout_id} default width");

        // Grow workspace 1 by +0.10 -> 1226 px.
        desk.apply(Action::ResizeMaster { delta: 0.05 });
        desk.apply(Action::ResizeMaster { delta: 0.05 });
        let ws1_resized_w = desk.rect(w1).width;
        assert_eq!(ws1_resized_w, 1226.0, "{layout_id} resized ws1 width");

        // Workspace 2: 2 windows -> must stay at default 1037 px.
        desk.apply(Action::SwitchWorkspace(2));

        let [w4, _] = desk.add_windows();
        assert!(
            (desk.state.master_ratio() - DEFAULT_MASTER_RATIO).abs() < 1e-5,
            "{layout_id} ws2 must keep default ratio"
        );
        assert_eq!(
            desk.rect(w4).width,
            default_w,
            "{layout_id} ws2 width must stay at default"
        );

        // Add a second output displaying workspace 3 -> independent split ratio.

        let out2 = second_output(3);
        desk.apply(Action::OutputAdded(out2));
        desk.apply(Action::FocusOutput { id: OutputId(2) });

        let [w6, _] = desk.add_windows();
        assert_eq!(
            desk.rect(w6).width,
            default_w,
            "{layout_id} output 2 ws3 must start at default width"
        );

        // Shrink output 2 (ws 3) via keyboard resize -> output 1 (ws 2) unchanged.
        desk.apply(Action::ResizeFocused {
            dx: -150.0,
            dy: 0.0,
        });
        let ws3_shrunk_w = desk.rect(w6).width;
        assert!(ws3_shrunk_w < default_w - 100.0);
        assert_eq!(
            desk.rect(w4).width,
            default_w,
            "{layout_id} output 1 ws2 must remain untouched"
        );

        // Switch output 1 back to workspace 1 -> restores 1226 px while output 2 keeps ws3's shrunk width.
        desk.apply(Action::FocusOutput { id: OutputId(1) });
        desk.apply(Action::SwitchWorkspace(1));
        assert_eq!(
            desk.rect(w1).width,
            ws1_resized_w,
            "{layout_id} ws1 must preserve its resized width"
        );
        assert_eq!(
            desk.rect(w6).width,
            ws3_shrunk_w,
            "{layout_id} output 2 ws3 must preserve its shrunk width"
        );
    }
}
