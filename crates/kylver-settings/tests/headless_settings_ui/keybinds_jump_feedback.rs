// SPDX-License-Identifier: MIT

use super::*;

#[derive(Clone, Copy)]
struct JumpTarget {
    layout: &'static str,
    key: &'static str,
    active: bool,
}

impl JumpTarget {
    fn label(self) -> String {
        format!("{}/{}/active={}", self.layout, self.key, self.active)
    }
}

struct HoverSnapshot {
    pos: (f32, f32),
    rest_rect: [f32; 4],
    fill_a: f32,
    inst: rune::render::Instance,
}

fn open_keybinds_at(size: (f32, f32)) -> Panel {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let state = SettingsState::new(trait_host, SettingsPage::Keybinds);
    CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, size, 1.0)
        .expect("create sized headless panel")
}

fn find_el<'a>(elements: &'a [rune::ElementInfo], key: &str) -> &'a rune::ElementInfo {
    elements
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
}

fn fill_alpha(el: &rune::ElementInfo) -> f32 {
    el.effective_fill.map_or(0.0, |c| c.a)
}

fn border_alpha(el: &rune::ElementInfo) -> f32 {
    el.border_color.map_or(0.0, |c| c.a)
}

fn step_interaction_frames(rt: &mut Panel, count: usize, context: &str) {
    let glass = rt.inspect_state(|s| s.glass_spec());
    for _ in 0..count {
        if let Some(commit) = rt
            .step_frame(0.05, glass)
            .unwrap_or_else(|err| panic!("{context}: step_frame failed: {err}"))
        {
            rt.on_frame_done(commit.slot_idx, commit.frame_seq);
        }
    }
}

fn box_instance_for(rt: &Panel, rect: [f32; 4]) -> Option<rune::render::Instance> {
    rt.instances().iter().copied().find(|inst| {
        (inst.rect[0] - rect[0]).abs() < 1.5
            && (inst.rect[1] - rect[1]).abs() < 1.5
            && (inst.rect[2] - rect[2]).abs() < 1.5
            && (inst.rect[3] - rect[3]).abs() < 1.5
    })
}

fn snapshot_el(rt: &Panel, key: &str) -> rune::ElementInfo {
    let els = rt.runtime().elements();
    find_el(&els, key).clone()
}

fn assert_rest_state(rt: &Panel, target: JumpTarget) -> rune::ElementInfo {
    let ctx = target.label();
    let rest_el = snapshot_el(rt, target.key);
    let fill_a = fill_alpha(&rest_el);
    let border_a = border_alpha(&rest_el);
    if target.active {
        assert!(
            fill_a > 0.15 && border_a > 0.5,
            "{ctx}: active rest must show accent fill and border (fill_a={fill_a}, border_a={border_a})"
        );
    } else {
        assert!(
            fill_a == 0.0 && border_a == 0.0,
            "{ctx}: inactive rest must stay transparent (fill_a={fill_a}, border_a={border_a})"
        );
    }
    rest_el
}

fn assert_hover_state(
    rt: &mut Panel,
    target: JumpTarget,
    rest_el: &rune::ElementInfo,
) -> HoverSnapshot {
    let ctx = target.label();
    let rest_fill_a = fill_alpha(rest_el);
    let (x, y) = rt
        .runtime()
        .find(target.key)
        .unwrap_or_else(|| panic!("{ctx}: missing"));
    rt.pointer_move(x, y);
    assert!(rt.needs_frame(), "{ctx}: hover must mark panel dirty");
    step_expect_frame(rt, &format!("{ctx} hover"));
    step_interaction_frames(rt, 3, &format!("{ctx} hover settle"));

    let hover_el = snapshot_el(rt, target.key);
    let hover_fill_a = fill_alpha(&hover_el);
    assert_eq!(
        hover_el.rect, rest_el.rect,
        "{ctx}: hover must not shift bounds"
    );
    assert!(
        hover_fill_a - rest_fill_a >= 0.12,
        "{ctx}: hover fill delta too weak (rest={rest_fill_a}, hover={hover_fill_a})"
    );
    let hover_inst = box_instance_for(rt, hover_el.rect)
        .unwrap_or_else(|| panic!("{ctx}: hover must emit a box instance"));
    assert!(
        hover_inst.fill[3] > rest_fill_a + 0.12 && hover_inst.border[3] > 0.5,
        "{ctx}: hover instance must paint fill and border (inst fill={:?}, border={:?})",
        hover_inst.fill,
        hover_inst.border
    );
    HoverSnapshot {
        pos: (x, y),
        rest_rect: rest_el.rect,
        fill_a: hover_fill_a,
        inst: hover_inst,
    }
}

fn assert_press_state(rt: &mut Panel, target: JumpTarget, hover: &HoverSnapshot) {
    let ctx = target.label();
    dispatch_pointer_button(rt, hover.pos.0, hover.pos.1, PointerButton::Primary, true);
    step_expect_frame(rt, &format!("{ctx} press down"));
    step_interaction_frames(rt, 2, &format!("{ctx} press hold"));
    let press_el = snapshot_el(rt, target.key);
    let press_fill_a = fill_alpha(&press_el);
    assert_eq!(
        press_el.rect, hover.rest_rect,
        "{ctx}: press must not shift bounds"
    );
    assert!(
        press_fill_a > hover.fill_a + 0.05,
        "{ctx}: press must deepen fill beyond hover (hover={}, press={press_fill_a})",
        hover.fill_a
    );
    let press_inst = box_instance_for(rt, press_el.rect)
        .unwrap_or_else(|| panic!("{ctx}: press must emit a box instance"));
    assert!(
        press_inst.fill[3] > hover.inst.fill[3] + 0.05,
        "{ctx}: press instance must deepen fill (hover={:?}, press={:?})",
        hover.inst.fill,
        press_inst.fill
    );

    dispatch_pointer_button(rt, hover.pos.0, hover.pos.1, PointerButton::Primary, false);
    step_expect_frame(rt, &format!("{ctx} press up"));
    rt.pointer_move(5.0, 5.0);
    step_interaction_frames(rt, 8, &format!("{ctx} leave settle"));
}

fn assert_jump_link_feedback(rt: &mut Panel, target: JumpTarget) {
    let rest_el = assert_rest_state(rt, target);
    let hover = assert_hover_state(rt, target, &rest_el);
    assert_press_state(rt, target, &hover);
}

#[test]
fn issue_770_jump_links_show_hover_and_press_feedback_in_both_layouts() {
    for (layout, size) in [
        ("single-row", (960.0, 720.0)),
        ("wide-grid", (1440.0, 900.0)),
    ] {
        let mut rt = open_keybinds_at(size);
        rt.runtime_mut().settle_all();
        rt.mark_dirty();
        step_expect_frame(&mut rt, layout);

        let (fx, fy) = rt.runtime().find("keybinds-filter-0").expect("filter-0");
        rt.pointer_move(fx, fy);
        step_expect_frame(&mut rt, &format!("{layout} filter-0 hover"));
        step_interaction_frames(&mut rt, 3, &format!("{layout} filter-0 hover settle"));
        let filter_fill_hover = fill_alpha(&snapshot_el(&rt, "keybinds-filter-0"));
        rt.pointer_move(5.0, 5.0);
        step_interaction_frames(&mut rt, 8, &format!("{layout} leave filter-0"));

        assert_jump_link_feedback(
            &mut rt,
            JumpTarget {
                layout,
                key: "keybinds-jump-shell-apps",
                active: false,
            },
        );

        click_control(
            &mut rt,
            "keybinds-jump-workflows",
            "activate workflows jump",
        );
        rt.pointer_move(5.0, 5.0);
        step_interaction_frames(&mut rt, 10, &format!("{layout} leave workflows"));
        rt.runtime_mut().settle_all();
        rt.mark_dirty();
        step_expect_frame(&mut rt, &format!("{layout} workflows active rest"));
        assert_jump_link_feedback(
            &mut rt,
            JumpTarget {
                layout,
                key: "keybinds-jump-workflows",
                active: true,
            },
        );

        let (wx, wy) = rt
            .runtime()
            .find("keybinds-jump-workflows")
            .expect("workflows jump");
        rt.pointer_move(wx, wy);
        step_expect_frame(&mut rt, &format!("{layout} active hover parity"));
        step_interaction_frames(&mut rt, 3, &format!("{layout} active hover parity settle"));
        let active_jump_hover_a = fill_alpha(&snapshot_el(&rt, "keybinds-jump-workflows"));
        assert!(
            (active_jump_hover_a - filter_fill_hover).abs() <= 0.02,
            "{layout}: active jump hover ({active_jump_hover_a}) should match active filter segment hover ({filter_fill_hover})"
        );
    }
}
