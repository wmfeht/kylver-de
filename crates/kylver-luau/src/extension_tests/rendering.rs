// SPDX-License-Identifier: MIT

use super::*;

const DEMO_MANIFEST: &str = r#"
id = "kylver.demo"
name = "Demo Extension"
version = "0.1.0"
kinds = ["bar", "panel", "modal", "hud"]
capabilities = ["ui", "compositor"]

[defaults]
label = "Kylver"

[modal]
placement = "center"
width = 520
chrome = "card"
commands = ["demo", "quick-demo"]

[[settings_schema]]
key = "label"
label = "Display Label"
type = "string"
"#;

const DEMO_SCRIPT: &str = r##"
local M = {}

function M.init(ctx)
    local workspaces = shell.compositor.workspaces()
    return {
        label = ctx.config.label or "Fallback",
        clicks = 0,
        workspace_count = #workspaces,
        opened_with = nil,
        last_key = nil,
        closed_reason = nil,
    }
end

function M.render_bar(state, monitor_ctx)
    return ui.row({ gap = 6, align = "center", key = "bar-root" }, {
        ui.bar_icon_button({
            key = "btn",
            glyph = "K",
            label = state.label .. ":" .. tostring(state.clicks),
            active = monitor_ctx.panel_open == true,
            on_press = ui.action("increment", { step = 2 }),
        }),
        ui.dot({ diameter = 8, fill = "accent" }),
    })
end

function M.render_panel(state, _panel_ctx)
    return ui.col({ gap = 8, padding = { v = 8, h = 12 } }, {
        ui.panel_hero({
            title = state.label,
            subtitle = "Workspaces: " .. tostring(state.workspace_count),
            trailing = ui.button({
                label = "Toggle",
                variant = "primary",
                on_press = "toggle_ui",
            }),
        }),
        ui.section_header({ title = "Controls" }),
        ui.slider({
            label = "Volume",
            min = 0,
            max = 100,
            value = 42,
            unit = "%",
            ticks = {
                0,
                { value = 50, label = "Half" },
                { value = 75, snap = true },
                { value = 100, snap = true, snap_threshold = 4 },
            },
            on_change = "set_volume",
        }),
        ui.canvas({
            width = 120,
            height = 40,
            ops = {
                ui.draw.rect({ x = 2, y = 2, width = 116, height = 36, fill = "#1e1e2e", radius = 6 }),
                ui.draw.circle({ cx = 20, cy = 20, radius = 8, fill = "accent" }),
                ui.draw.line({ x1 = 35, y1 = 20, x2 = 100, y2 = 20, stroke = "#cdd6f4", stroke_width = 2 }),
                ui.draw.text({ x = 60, y = 12, text = "OK", align = "center" }),
            },
        }),
        ui.separator(),
        ui.menu_row({ label = "Close", danger = true, on_press = "close" }),
    })
end

function M.on_open(state, args, _modal_ctx)
    if args and args.abort then
        return { cancel = true, notify = "blocked" }
    end
    state.opened_with = args and args.query or "default"
    return { cancel = false }
end

function M.render_modal(state, _modal_ctx)
    return ui.box({
        key = "modal-card",
        radius = 12,
        motion = "snap",
        transition = { opacity = 0.0, scale = 0.96, enter_spring = { duration = 0.2, bounce = 0.1 } },
        shadow = { { x = 0, y = 8, blur = 24, color = "#00000066" } },
        gradient = {
            angle_deg = 90,
            stops = {
                { pos = 0.0, color = "#1e1e2e" },
                { pos = 1.0, color = "#181825" },
            },
        },
        surface_effects = "panel",
    }, {
        ui.text("Query: " .. tostring(state.opened_with), { align = "center", font_weight = "semibold" }),
    })
end

function M.on_key(state, ev)
    state.last_key = ev.key
    return ev.key == "Enter"
end

function M.on_close(state, reason)
    state.closed_reason = reason
end

function M.render_hud(state, _overlay_ctx)
    return ui.text("HUD:" .. tostring(state.clicks))
end

function M.on_action(state, action_id, payload)
    if action_id == "increment" then
        state.clicks = state.clicks + (payload and payload.step or 1)
    elseif action_id == "toggle_ui" then
        shell.ui.toggle_panel("kylver.demo", "DP-1")
    end
end

return M
"##;

#[test]
fn bar_panel_modal_and_hud_extensions_build_view_nodes_and_dispatch_actions() {
    let tmp = TempDir::new().expect("tempdir");
    let bundled = tmp.path().join("bundled");
    let ext_dir = bundled.join("kylver.demo");

    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: DEMO_MANIFEST,
            init_luau: DEMO_SCRIPT,
        },
    );
    let host = Arc::new(MockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(bundled), None);
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "expected clean discovery, got {errs:?}");

    let list = mgr.list_extensions();
    assert_eq!(list.len(), 1);

    let demo = &list[0];
    assert_eq!(demo.id, "kylver.demo");
    assert_eq!(demo.source, ManifestSource::Bundled);
    assert_eq!(demo.status, ExtensionStatus::Active);

    assert_bar_actions(&mut mgr, &host);
    assert_panel_controls(&mut mgr);
    assert_modal_lifecycle(&mut mgr);
    // HUD render
    let hud = mgr
        .render_hud("kylver.demo", &OverlayCtx::default())
        .expect("hud node");
    assert!(matches!(hud, ViewNode::Text { text, .. } if text == "HUD:3"));
    let diag = mgr.diagnostics("kylver.demo").expect("final diagnostics");
    assert_eq!(diag.panel_renders, 1);
    assert_eq!(diag.modal_renders, 1);
    assert_eq!(diag.hud_renders, 1);
}

fn assert_bar_actions(mgr: &mut ExtensionManager, host: &MockHostBridge) {
    // Bar render + caching
    let ctx = MonitorCtx::default();
    let node1 = mgr.render_bar("kylver.demo", &ctx).expect("bar node");
    match &node1 {
        ViewNode::Row { children, .. } => {
            assert_eq!(children.len(), 2);
            assert!(matches!(
                &children[0],
                ViewNode::BarIconButton {
                    label: Some(l),
                    active: false,
                    ..
                } if l == "Kylver:0"
            ));
        }
        other => panic!("expected Row, got {other:?}"),
    }
    let _ = mgr.render_bar("kylver.demo", &ctx).expect("bar cache hit");
    let diag = mgr.diagnostics("kylver.demo").expect("diagnostics");
    assert_eq!(diag.bar_renders, 1);
    assert_eq!(diag.bar_cache_hits, 1);

    // Action dispatch mutates state and busts cache
    mgr.dispatch_action("kylver.demo", "increment", serde_json::json!({ "step": 3 }))
        .expect("dispatch increment");
    let node2 = mgr.render_bar("kylver.demo", &ctx).expect("bar node 2");
    assert!(matches!(
        node2,
        ViewNode::Row { ref children, .. }
            if matches!(&children[0], ViewNode::BarIconButton { label: Some(l), .. } if l == "Kylver:3")
    ));

    // Action calling shell.ui.toggle_panel hits HostBridge
    mgr.dispatch_action("kylver.demo", "toggle_ui", serde_json::Value::Null)
        .expect("dispatch toggle_ui");
    assert_eq!(host.ui_commands.lock().expect("lock ui_commands").len(), 1);
}

fn assert_panel_controls(mgr: &mut ExtensionManager) {
    let panel = mgr
        .render_panel("kylver.demo", &PanelCtx::default())
        .expect("panel node");

    let ViewNode::Col { children, .. } = panel else {
        panic!("expected Col, got {panel:?}")
    };
    assert_eq!(children.len(), 6);
    assert!(
        matches!(&children[0], ViewNode::PanelHero { subtitle: Some(s), .. } if s == "Workspaces: 2")
    );

    assert_panel_graphics(&children);
}

fn assert_panel_graphics(children: &[ViewNode]) {
    let ViewNode::Slider { ticks, .. } = &children[2] else {
        panic!("expected Slider, got {:?}", children[2]);
    };
    assert_eq!(ticks.len(), 4);
    assert_eq!(
        ticks[0],
        SliderTick {
            value: 0.0,
            label: None,
            snap: false,
            snap_threshold: None,
        }
    );
    assert_eq!(
        ticks[1],
        SliderTick {
            value: 50.0,
            label: Some("Half".to_owned()),
            snap: false,
            snap_threshold: None,
        }
    );
    assert_eq!(
        ticks[2],
        SliderTick {
            value: 75.0,
            label: None,
            snap: true,
            snap_threshold: None,
        }
    );
    assert_eq!(
        ticks[3],
        SliderTick {
            value: 100.0,
            label: None,
            snap: true,
            snap_threshold: Some(4.0),
        }
    );
    assert!(matches!(&children[3], ViewNode::Canvas { ops, .. } if ops.len() == 4));
}

fn assert_modal_lifecycle(mgr: &mut ExtensionManager) {
    // Modal alias lookup + lifecycle hooks
    assert_eq!(
        mgr.resolve_modal_id("quick-demo").as_deref(),
        Some("kylver.demo")
    );
    assert_eq!(
        mgr.modal_spec("kylver.demo").expect("modal spec").chrome,
        ModalChrome::Card
    );
    let cancelled = mgr
        .on_modal_open(
            "kylver.demo",
            serde_json::json!({ "abort": true }),
            &ModalCtx::default(),
        )
        .expect("cancel outcome");
    assert!(cancelled.cancel);
    assert_eq!(cancelled.notify.as_deref(), Some("blocked"));

    let opened = mgr
        .on_modal_open(
            "kylver.demo",
            serde_json::json!({ "query": "firefox" }),
            &ModalCtx::default(),
        )
        .expect("open outcome");
    assert!(!opened.cancel);
    let modal = mgr
        .render_modal("kylver.demo", &ModalCtx::default())
        .expect("modal node");

    assert_modal_card(&modal);
    assert!(mgr.on_modal_key("kylver.demo", serde_json::json!({ "key": "Enter" })));
    assert!(!mgr.on_modal_key("kylver.demo", serde_json::json!({ "key": "Escape" })));
    mgr.on_modal_close("kylver.demo", "escape");
}

fn assert_modal_card(modal: &ViewNode) {
    let ViewNode::Box { props, children } = modal else {
        panic!("expected modal box, got {modal:?}")
    };
    assert_eq!(
        props.style.motion,
        Some(SpringSpec::Preset("snap".to_owned()))
    );
    assert_eq!(props.style.surface_effects, Some(SurfaceEffectsRole::Panel));
    assert!(matches!(&children[0], ViewNode::Text { text, .. } if text == "Query: firefox"));
}
