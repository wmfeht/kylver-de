// SPDX-License-Identifier: MIT

use super::*;
use serde_json::Value;

fn open(scale: f32, mode: &str, args: Value) -> ModalLayoutHarness {
    open_with_manager(scale, mode, args).0
}

fn open_with_manager(
    scale: f32,
    mode: &str,
    args: Value,
) -> (ModalLayoutHarness, Arc<Mutex<ExtensionManager>>) {
    let bridge = Arc::new(PickerMockBridge::default());
    // The large fixtures exercise the ViewNode limit, not the CPU speed of the test host.
    let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None)
        .with_interrupt_budget(std::time::Duration::from_secs(2));
    assert!(mgr.discover_and_load().is_empty());
    let dispatcher = ShellDispatcher::noop();
    let mgr = Arc::new(Mutex::new(mgr));
    let surface = LuauModalSurface::new(
        Arc::clone(&mgr),
        ActiveModalState::new(),
        dispatcher.clone(),
    );
    let mut snapshot = ServiceHub::offline().snapshot();
    snapshot.theme.tokens.motion.animations_enabled = false;
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(snapshot),
        None,
        (1440.0, 900.0),
        scale,
        true,
    );
    let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);
    harness.open_modal(&[format!("menu.{mode}"), args.to_string()]);
    harness.step(0.0);
    harness.settle_and_step();
    (harness, mgr)
}

fn rect(h: &ModalLayoutHarness, key: &str) -> [f32; 4] {
    h.element_rect(&format!("luau:kylver.menu-dialog:menu-{key}"))
}

fn center(r: [f32; 4], axis: usize) -> f32 {
    r[axis] + r[axis + 2] * 0.5
}

fn centered(h: &ModalLayoutHarness, key: &str, label: &str) {
    let full_key = format!("luau:kylver.menu-dialog:menu-{key}");
    let els = h.runtime.runtime().elements();
    let outer_el = els
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(full_key.as_str()))
        .expect("outer element");
    let outer = outer_el.rect;
    let inner = els
        .iter()
        .find(|el| {
            !el.exiting && el.path.starts_with(&outer_el.path) && el.text.as_deref() == Some(label)
        })
        .expect("rendered label")
        .rect;
    assert!(inner[2] < outer[2], "{key}: label must hug its content");
    for axis in 0..2 {
        assert!(
            (center(outer, axis) - center(inner, axis)).abs() < 1.0,
            "{key}: {inner:?} off-center in {outer:?}"
        );
    }
}

fn options() -> Value {
    let rows: Vec<_> = (1..=15).map(|n| format!("Option {n}")).collect();
    json!({"multiple": true, "options": rows})
}

#[test]
fn compact_actions_leave_space_for_shortcuts() {
    for (mode, args, button, label) in [
        ("input", json!({}), "input-submit", "OK"),
        ("select", options(), "select-apply-btn", "Apply"),
    ] {
        let mut narrow = args.clone();
        narrow["width"] = json!(240);
        for input in [args, narrow] {
            let is_narrow = input["width"] == json!(240);
            let h = open(1.0, mode, input);
            let [x, _, width, _] = rect(&h, button);
            let [left, _, available, _] = rect(&h, &format!("{mode}-footer"));
            let [hint, _, text_width, _] = rect(&h, &format!("{mode}-hint"));
            let actions_start = if mode == "input" {
                rect(&h, "input-cancel")[0]
            } else {
                rect(&h, "select-cancel-btn")[0]
            };
            assert!(
                x + width <= left + available + 0.5,
                "{label} outside footer"
            );
            assert!(
                width < 100.0 && text_width > 40.0,
                "{label}: {width}, hint: {text_width}"
            );
            if !is_narrow {
                assert!(hint + text_width + 7.5 <= actions_start);
            }
            centered(&h, button, label);
        }
    }
}

#[test]
fn confirmation_actions_align_in_footer_with_cancel_focused_by_default() {
    for scale in [1.0, 2.0] {
        let h = open(scale, "confirm", json!({"confirm_label": "Restart"}));
        let hint = rect(&h, "confirm-hint");
        let cancel = rect(&h, "confirm-cancel");
        let apply = rect(&h, "confirm-apply");
        let footer = rect(&h, "confirm-footer");
        let actions = rect(&h, "confirm-actions");
        assert!(
            cancel[0] >= actions[0] - 0.5 && apply[0] + apply[2] <= actions[0] + actions[2] + 0.5
        );
        assert!(
            hint[0] + hint[2] <= actions[0] + 0.5,
            "hint must stay left of actions"
        );
        assert!((actions[0] + actions[2] - (footer[0] + footer[2])).abs() < 1.5);
        assert!((center(hint, 1) - center(actions, 1)).abs() < 1.5);
        assert!((center(cancel, 1) - center(apply, 1)).abs() < 1.0);
        centered(&h, "confirm-cancel", "Cancel");

        let apply_el = h
            .runtime
            .runtime()
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some("luau:kylver.menu-dialog:menu-confirm-apply"))
            .expect("confirm-apply button");
        let label_el = h
            .runtime
            .runtime()
            .elements()
            .into_iter()
            .find(|el| el.text.as_deref() == Some("Restart"))
            .expect("Restart label");
        let icon_el = h
            .runtime
            .runtime()
            .elements()
            .into_iter()
            .find(|el| {
                el.path.starts_with(&apply_el.path)
                    && el.path != apply_el.path
                    && el.path != label_el.path
                    && el.rect[2] > 0.0
                    && el.rect[2] < apply[2]
            })
            .expect("confirm-apply leading icon");
        let group_left = icon_el.rect[0].min(label_el.rect[0]);
        let group_right =
            (icon_el.rect[0] + icon_el.rect[2]).max(label_el.rect[0] + label_el.rect[2]);
        let group_center_x = (group_left + group_right) * 0.5;
        assert!(
            (group_center_x - center(apply, 0)).abs() < 1.5,
            "confirm-apply icon+label group off-center: group=[{group_left}, {group_right}] in {apply:?}"
        );
        assert!(
            (center(label_el.rect, 1) - center(apply, 1)).abs() < 1.0,
            "confirm-apply label vertically off-center: {:?} in {apply:?}",
            label_el.rect
        );
    }
}

#[test]
fn leading_glyphs_are_centered_in_their_slots() {
    for scale in [1.0, 2.0] {
        let power = open(scale, "power", json!({}));
        let outer = rect(&power, "power-icon:lock");
        let outer_el = power
            .runtime
            .runtime()
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some("luau:kylver.menu-dialog:menu-power-icon:lock"))
            .expect("power lock icon slot");
        let inner = power
            .runtime
            .runtime()
            .elements()
            .into_iter()
            .find(|el| {
                el.path.starts_with(&outer_el.path) && el.path != outer_el.path && el.rect[2] > 0.0
            })
            .expect("power lock vector icon")
            .rect;
        for axis in 0..2 {
            assert!(
                (center(outer, axis) - center(inner, axis)).abs() < 1.0,
                "power-icon:lock: {inner:?} off-center in {outer:?}"
            );
        }
        let select = open(scale, "select", options());
        centered(&select, "opt-icon:1", "○");
    }
}

fn navigate(h: &mut ModalLayoutHarness, key: Key) {
    assert!(h.runtime.update_state(|host, tx| {
        host.component
            .on_key(&host.ctx, &KeyEvent::from(key), tx, &host.dispatcher)
    }));
    h.settle_and_step();
}

fn contains_row(bounds: [f32; 4], row: [f32; 4]) -> bool {
    let [_, y, _, height] = bounds;
    let [_, top, _, size] = row;
    top >= y - 0.5 && top + size <= y + height + 0.5
}

fn list_bounds(h: &ModalLayoutHarness, viewport: &str) -> [f32; 4] {
    let prefix = format!("luau:kylver.menu-dialog:menu-{viewport}");
    h.runtime
        .runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_ref().is_some_and(|k| k.starts_with(&prefix)))
        .expect("active scroll viewport")
        .rect
}

fn check_scroll(h: &mut ModalLayoutHarness, viewport: &str, row: &str) {
    let bounds = list_bounds(h, viewport);
    let visible = |h: &ModalLayoutHarness, index| {
        contains_row(bounds, rect(h, &format!("{row}-row:{index}")))
    };
    assert!(visible(h, 1));
    wheel(h, bounds, -1000.0);
    assert!(!visible(h, 1), "{viewport}: wheel did not move the list");
    assert!(visible(h, 15), "{viewport}: wheel did not reach last row");
    navigate(h, Key::Home);
    assert!(visible(h, 1), "{viewport}: Home did not reveal first row");
    navigate(h, Key::End);
    assert!(visible(h, 15), "{viewport}: End did not reveal last row");
}

#[test]
fn wheel_and_keyboard_reach_last_option() {
    let mut h = open(1.0, "select", options());
    check_scroll(&mut h, "select-scroll", "opt");
    let last = rect(&h, "opt-row:15");
    h.click(center(last, 0), center(last, 1));
    h.settle_and_step();
    centered(&h, "opt-icon:15", "✓");
}

#[test]
fn wheel_and_keyboard_reach_last_binding() {
    let rows: Vec<_> = (1..=15)
        .map(|n| json!({"label": format!("Action {n}"), "keys": format!("Super+{n}")}))
        .collect();
    let mut h = open(1.0, "keybindings", json!({"keybindings": rows}));
    check_scroll(&mut h, "kb-scroll", "kb");
}

fn wheel(h: &mut ModalLayoutHarness, bounds: [f32; 4], delta: f32) {
    h.runtime
        .pointer_scroll(center(bounds, 0), center(bounds, 1), 0.0, delta);
    h.settle_and_step();
}

fn list_args(count: usize) -> Value {
    let rows: Vec<_> = (1..=count)
        .map(|n| json!({"label": format!("Item {n:04}"), "keys": "Super+X"}))
        .collect();
    json!({"multiple": true, "options": rows})
}

#[test]
fn reopening_a_visible_list_after_end_reveals_the_first_row() {
    let args = list_args(15);
    for (mode, viewport, first) in [
        ("select", "select-scroll", "opt-row:1"),
        ("keybindings", "kb-scroll", "kb-row:1"),
    ] {
        let (mut h, mgr) = open_with_manager(1.0, mode, args.clone());
        navigate(&mut h, Key::End);
        assert!(!contains_row(list_bounds(&h, viewport), rect(&h, first)));
        // The shell.ui.open_modal bridge can replace the request with generation 1 again.
        let mut replacement = args.clone();
        replacement["mode"] = json!(mode);
        let ctx = ModalCtx {
            open_generation: 1,
            args: replacement.clone(),
            ..ModalCtx::default()
        };
        mgr.lock()
            .expect("extension manager")
            .on_modal_open("kylver.menu-dialog", replacement, &ctx)
            .expect("replace dialog");
        h.settle_and_step();
        assert!(contains_row(list_bounds(&h, viewport), rect(&h, first)));
    }
}

#[test]
fn smooth_wheel_deltas_accumulate_across_frames_but_not_across_opens() {
    let args = list_args(300);
    let mut h = open(1.0, "select", args.clone());
    let bounds = list_bounds(&h, "select-scroll");
    wheel(&mut h, bounds, -4.0);
    h.open_modal(&["menu.select".into(), args.to_string()]);
    h.settle_and_step();
    let first_option = |h: &ModalLayoutHarness| {
        h.runtime
            .runtime()
            .elements()
            .into_iter()
            .filter(|el| !el.exiting)
            .filter_map(|el| {
                el.key?
                    .strip_prefix("luau:kylver.menu-dialog:menu-opt-row:")?
                    .parse::<usize>()
                    .ok()
            })
            .min()
    };
    for _ in 0..2 {
        wheel(&mut h, bounds, -4.0);
        assert_eq!(first_option(&h), Some(1));
    }
    wheel(&mut h, bounds, -4.0);
    assert_eq!(first_option(&h), Some(2));
}

#[test]
fn oversized_lists_keep_wheel_and_keyboard_access_within_the_node_budget() {
    // Five nodes per item already exceed the sandbox's 16,384-node budget.
    let args = list_args(3300);
    for (mode, viewport, row) in [
        ("select", "select-scroll", "opt"),
        ("keybindings", "kb-scroll", "kb"),
    ] {
        let mut h = open(1.0, mode, args.clone());
        let visible = |h: &ModalLayoutHarness, index| {
            contains_row(
                list_bounds(h, viewport),
                rect(h, &format!("{row}-row:{index}")),
            )
        };
        assert!(visible(&h, 1));
        let bounds = list_bounds(&h, viewport);
        wheel(&mut h, bounds, -50.0 * crate::DEFAULT_WHEEL_STEP_PX);
        assert!(visible(&h, 51));
        wheel(&mut h, bounds, -50000.0);
        assert!(visible(&h, 3300));
        navigate(&mut h, Key::Down);
        assert!(visible(&h, 2), "wheel must not move the keyboard cursor");
        navigate(&mut h, Key::End);
        assert!(visible(&h, 3300));
        wheel(&mut h, bounds, 50000.0);
        assert!(visible(&h, 1));
        navigate(&mut h, Key::Up);
        assert!(visible(&h, 3299));
        navigate(&mut h, Key::Home);
        assert!(visible(&h, 1));
    }
}

#[test]
fn keybindings_modal_reports_bounded_blur_rect_and_dismisses_on_escape() {
    let rows: Vec<_> = (1..=6)
        .map(|n| {
            json!({
                "id": format!("action_{n}"),
                "chord": format!("Mod+{n}"),
                "label": format!("Action {n}"),
                "description": "Test binding.",
                "category": "Windows & Layout",
                "overridden": false,
            })
        })
        .collect();
    let (mut h, mgr) = open_with_manager(1.0, "keybindings", json!({ "keybindings": rows }));
    let elems = h.runtime.runtime().elements();
    let mut blur = None;
    h.runtime.update_state(|host, _| {
        blur = host.component.blur_rect(&host.ctx, &elems);
        false
    });
    let blur = blur.expect("keybindings modal must report a bounded blur rect");
    assert!(blur.width > 0 && blur.height > 0);
    assert!(
        blur.width < 1440 && blur.height < 900,
        "blur rect {blur:?} must not cover the full 1440x900 output"
    );

    navigate(&mut h, Key::Escape);
    let state = mgr
        .lock()
        .expect("extension manager")
        .on_ipc("kylver.menu-dialog", "state", Vec::new())
        .expect("menu-dialog ipc state");
    assert_eq!(state["opened"], json!(false));

    h.runtime.update_state(|host, _| {
        let _ = host
            .component
            .on_command("close", &[], &host.dispatcher)
            .expect("close modal");
        host.component.on_hide();
        false
    });
    let closed_elems = h.runtime.runtime().elements();
    let mut closed_blur = None;
    h.runtime.update_state(|host, _| {
        closed_blur = host.component.blur_rect(&host.ctx, &closed_elems);
        false
    });
    assert!(closed_blur.is_none());
}
