// SPDX-License-Identifier: MIT

use super::*;

mod placement;

#[test]
fn floating_bar_popup_clears_each_edge_by_one_gap() {
    use crate::BarEdge;

    let (bridge, hub, _rx) = make_bridge();
    for edge in [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right] {
        let mut cfg = hub.snapshot().config;
        cfg.bar.position = edge;
        cfg.bar.floating = true;
        cfg.bar.floating_margin_x = 20.0;
        cfg.bar.floating_margin_y = 12.0;
        hub.set_config(cfg);
        bridge
            .ui_command(
                "clock",
                UiCommand::OpenPopup {
                    popup_id: None,
                    monitor: None,
                },
            )
            .expect("open popup");
        let popups = bridge.popups().lock().expect("popups lock");
        let kind = &popups.active().expect("active popup").kind;
        let rect = kind.card_rect();
        let (_, _, (w, h)) = kind.bar_geometry();
        match edge {
            BarEdge::Top => assert_eq!(rect.y, 30.0 + 12.0 + 8.0),
            BarEdge::Bottom => assert_eq!(h - rect.y - rect.height, 30.0 + 12.0 + 8.0),
            BarEdge::Left => assert_eq!(rect.x, 32.0 + 20.0 + 8.0),
            BarEdge::Right => assert_eq!(w - rect.x - rect.width, 32.0 + 20.0 + 8.0),
        }
    }
}

fn check_panel_toggle(bridge: &RealHostBridge, rx: &mpsc::Receiver<ShellAction>) {
    let open_res = bridge
        .ui_command(
            "clock",
            UiCommand::TogglePanel {
                panel_id: Some("clock".to_owned()),
                monitor: None,
            },
        )
        .expect("open panel");
    assert_eq!(open_res["visible"], json!(true));
    assert_eq!(
        bridge
            .popups()
            .lock()
            .expect("popups lock")
            .active_popout_owner(),
        Some("clock")
    );
    assert_eq!(
        rx.try_recv().expect("show panel"),
        ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned())
    );
    assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);

    let close_res = bridge
        .ui_command(
            "clock",
            UiCommand::TogglePanel {
                panel_id: Some("clock".to_owned()),
                monitor: None,
            },
        )
        .expect("toggle off panel");
    assert_eq!(close_res["visible"], json!(false));
    assert_eq!(
        rx.try_recv().expect("hide panel"),
        ShellAction::HidePanel(LUAU_PANEL_SURFACE_ID.to_owned())
    );
    assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);
}

#[test]
fn ui_commands_toggle_panel_modal_hud_and_toast() {
    let (bridge, hub, rx) = make_bridge();

    check_panel_toggle(&bridge, &rx);

    bridge
        .ui_command(
            "picker",
            UiCommand::OpenModal {
                modal_id: "picker".to_owned(),
                args: json!({ "query": "nord" }),
                monitor: None,
            },
        )
        .expect("open modal");
    assert!(bridge.active_modal().is_active("picker"));
    assert_eq!(
        rx.try_recv().expect("show modal"),
        ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned())
    );
    assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);

    bridge
        .ui_command(
            "picker",
            UiCommand::CloseModal {
                modal_id: Some("picker".to_owned()),
                reason: Some("escape".to_owned()),
            },
        )
        .expect("close modal");
    assert!(!bridge.active_modal().is_open());
    assert_eq!(
        rx.try_recv().expect("hide modal"),
        ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned())
    );
    assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);

    bridge
        .ui_command(
            "osd",
            UiCommand::Custom {
                name: "show_toast".to_owned(),
                payload: json!({ "summary": "Volume", "body": "80%" }),
            },
        )
        .expect("show toast");
    assert_eq!(hub.notifications().snapshot().active_toasts.len(), 1);
}

fn write_modal(tmp: &TempDir) {
    // Target modal extension with a command alias.
    let modal_dir = tmp.path().join("theme-picker");
    std::fs::create_dir_all(&modal_dir).expect("mkdir modal");
    std::fs::write(
        modal_dir.join("manifest.toml"),
        r#"
id = "test.picker"
name = "Picker"
version = "0.1.0"
kinds = ["modal"]

[modal]
commands = ["pick-theme"]
placement = "center"
width = 520
height = 400
"#,
    )
    .expect("modal manifest");
    std::fs::write(
        modal_dir.join("init.luau"),
        r#"
local ext = {}
function ext.init()
    return { opens = 0, closes = 0 }
end
function ext.on_open(state, _args, _ctx)
    state.opens = (state.opens or 0) + 1
end
function ext.on_close(state, _reason)
    state.closes = (state.closes or 0) + 1
end
function ext.render_modal(state, _ctx)
    return ui.text(string.format("o=%d,c=%d", state.opens or 0, state.closes or 0))
end
return ext
"#,
    )
    .expect("modal script");
}

fn write_modal_caller(tmp: &TempDir) {
    // Caller bar extension that opens and closes the modal from inside on_action.
    let caller_dir = tmp.path().join("caller");
    std::fs::create_dir_all(&caller_dir).expect("mkdir caller");
    std::fs::write(
        caller_dir.join("manifest.toml"),
        r#"
id = "test.caller"
name = "Caller"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["ui"]
"#,
    )
    .expect("caller manifest");
    std::fs::write(
        caller_dir.join("init.luau"),
        r#"
local ext = {}
function ext.on_action(_state, action, _payload)
    if action == "open" then
        shell.ui.open_modal("pick-theme", { preset = "nord" })
    elseif action == "close" then
        shell.ui.close_modal("pick-theme", "done")
    end
end
return ext
"#,
    )
    .expect("caller script");
}

fn open_from_callback(ext_mgr: &Mutex<ExtensionManager>, bridge: &RealHostBridge) {
    // Open modal via command alias from inside Luau on_action (while ExtensionManager lock is held).
    {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        mgr.dispatch_action("test.caller", "open", json!({}))
            .expect("dispatch open");
    }
    let active = bridge.active_modal().get().expect("modal should be active");
    assert_eq!(active.ext_id, "test.picker");
    assert_eq!(active.spec.width, Some(520.0));
    assert_eq!(active.spec.height, Some(400.0));
}

fn close_from_callback(ext_mgr: &Mutex<ExtensionManager>, bridge: &RealHostBridge) {
    // Close modal via command alias from inside Luau on_action.
    {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        mgr.dispatch_action("test.caller", "close", json!({}))
            .expect("dispatch close");
    }
    assert!(!bridge.active_modal().is_open());
}

#[test]
fn modal_open_and_close_from_luau_callback_do_not_deadlock() {
    let (bridge, _hub, _rx) = make_bridge();
    let bridge = Arc::new(bridge);
    let tmp = TempDir::new().expect("tempdir");

    write_modal(&tmp);

    write_modal_caller(&tmp);

    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(tmp.path().to_path_buf()),
        None,
    )));
    bridge.attach_extensions(&ext_mgr);
    {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        assert!(mgr.discover_and_load().is_empty());
        bridge.refresh_modal_cache_from(&mgr);
    }

    open_from_callback(&ext_mgr, &bridge);

    // Wait for deferred on_modal_open to run.
    let modal_ctx = ModalCtx {
        monitor_name: "eDP-1".to_owned(),
        monitor_width: 1440,
        monitor_height: 900,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius: 10.0,
        reduce_motion: true,
        is_light: false,
        args: json!({}),
        open_generation: 1,
        ..ModalCtx::default()
    };
    let mut saw_open = false;
    for _ in 0..40 {
        let rendered = {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.render_modal("test.picker", &modal_ctx)
        };
        if let Some(kylver_luau::ViewNode::Text { text, .. }) = rendered
            && text.contains("o=1")
        {
            saw_open = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(saw_open, "deferred on_modal_open must run cleanly");

    close_from_callback(&ext_mgr, &bridge);

    let mut saw_close = false;
    for _ in 0..40 {
        let rendered = {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.render_modal("test.picker", &modal_ctx)
        };
        if let Some(kylver_luau::ViewNode::Text { text, .. }) = rendered
            && text.contains("c=1")
        {
            saw_close = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(saw_close, "deferred on_modal_close must run cleanly");
}

#[test]
fn ui_command_show_and_hide_tooltip_emit_owner_scoped_shell_actions() {
    let hub = ServiceHub::offline();
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true);

    let show_res = bridge
        .ui_command(
            "kylver.audio",
            UiCommand::ShowTooltip {
                text: "Volume 75%".to_owned(),
            },
        )
        .expect("ShowTooltip");
    assert_eq!(show_res["ok"], json!(true));

    let hide_res = bridge
        .ui_command("kylver.audio", UiCommand::HideTooltip)
        .expect("HideTooltip");
    assert_eq!(hide_res["ok"], json!(true));

    let actions: Vec<ShellAction> = rx.try_iter().collect();
    assert_eq!(
        actions,
        vec![
            ShellAction::ShowTooltip {
                owner: "kylver.audio".to_owned(),
                text: "Volume 75%".to_owned(),
                anchor_rect: None,
                monitor_name: None,
                monitor_global_id: None,
                is_panel: false,
            },
            ShellAction::HideTooltip {
                owner: Some("kylver.audio".to_owned()),
            },
        ]
    );

    hub.stop();
}

fn check_popup_anchor(bridge: &RealHostBridge) {
    {
        let popups = bridge.popups().lock().expect("popups lock");
        assert_eq!(popups.active_popout_owner(), Some("kylver.tray"));
        assert_eq!(popups.active_content_panel_id(), Some("manage"));
        assert_eq!(
            popups.active().expect("tray popup").kind.card_rect().y,
            52.0 + 8.0,
            "the output's cutout-adjusted zone already includes the floating margin"
        );
        assert_eq!(
            popups.active().and_then(|a| a.kind.monitor_global_id()),
            Some(7),
            "popup must inherit kylver.tray's registered bar anchor on DP-1"
        );
    }
}

fn open_manage_popup(bridge: &RealHostBridge, rx: &mpsc::Receiver<ShellAction>) {
    // 1. Opening `manage` popup from `kylver.tray` keeps owner_id = "kylver.tray" and
    //    sets content_panel_id = Some("manage") anchored to `kylver.tray`'s bar slot.
    let manage_res = bridge
        .ui_command(
            "kylver.tray",
            UiCommand::OpenPopup {
                popup_id: Some("manage".to_owned()),
                monitor: Some("DP-1".to_owned()),
            },
        )
        .expect("open tray manage popup");
    assert_eq!(manage_res["visible"], json!(true));
    assert_eq!(manage_res["owner_id"], json!("kylver.tray"));
    assert_eq!(manage_res["panel_id"], json!("manage"));
    check_popup_anchor(bridge);

    assert_eq!(
        rx.try_recv().expect("show luau-panel"),
        ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned())
    );
    assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);
}

fn switch_to_menu(bridge: &RealHostBridge, rx: &mpsc::Receiver<ShellAction>) {
    // 2. Closing a different sub-popup (`dbusmenu`) must NOT dismiss `manage`.
    let wrong_close = bridge
        .ui_command(
            "kylver.tray",
            UiCommand::ClosePopup {
                popup_id: Some("dbusmenu".to_owned()),
            },
        )
        .expect("close mismatched sub-popup");
    assert_eq!(wrong_close["closed"], json!(false));
    assert!(rx.try_recv().is_err());

    // 3. Switching to `dbusmenu` via TogglePopup replaces `manage` instead of toggling off.
    let dbus_res = bridge
        .ui_command(
            "kylver.tray",
            UiCommand::TogglePopup {
                popup_id: Some("dbusmenu".to_owned()),
                monitor: Some("DP-1".to_owned()),
            },
        )
        .expect("switch to dbusmenu popup");
    assert_eq!(dbus_res["visible"], json!(true));
    {
        let popups = bridge.popups().lock().expect("popups lock");
        assert_eq!(popups.active_popout_owner(), Some("kylver.tray"));
        assert_eq!(popups.active_content_panel_id(), Some("dbusmenu"));
    }
    assert_eq!(
        rx.try_recv().expect("show luau-panel"),
        ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned())
    );
    assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);
}

fn close_menu(bridge: &RealHostBridge, rx: &mpsc::Receiver<ShellAction>) {
    // 4. Closing `dbusmenu` dismisses the popup and hides LUAU_PANEL_SURFACE_ID.
    let close_res = bridge
        .ui_command(
            "kylver.tray",
            UiCommand::ClosePopup {
                popup_id: Some("dbusmenu".to_owned()),
            },
        )
        .expect("close dbusmenu popup");
    assert_eq!(close_res["closed"], json!(true));
    assert!(
        bridge
            .popups()
            .lock()
            .expect("popups lock")
            .active()
            .is_none()
    );
    assert_eq!(
        rx.try_recv().expect("hide luau-panel"),
        ShellAction::HidePanel(LUAU_PANEL_SURFACE_ID.to_owned())
    );
    assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);
}

fn check_foreign_close(bridge: &RealHostBridge, rx: &mpsc::Receiver<ShellAction>) {
    // 5. Closing `dbusmenu` while another extension owns the active popup must NOT steal it.
    let _ = bridge
        .ui_command(
            "kylver.audio",
            UiCommand::OpenPanel {
                panel_id: Some("kylver.audio".to_owned()),
                monitor: None,
            },
        )
        .expect("open audio panel");
    while rx.try_recv().is_ok() {}
    let foreign_close = bridge
        .ui_command(
            "kylver.tray",
            UiCommand::ClosePopup {
                popup_id: Some("dbusmenu".to_owned()),
            },
        )
        .expect("foreign close_popup");
    assert_eq!(foreign_close["closed"], json!(false));
    assert_eq!(
        bridge
            .popups()
            .lock()
            .expect("popups lock")
            .active_popout_owner(),
        Some("kylver.audio")
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn sub_popup_commands_preserve_extension_owner_anchor_and_targeted_close() {
    let hub = ServiceHub::offline();
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let bridge =
        RealHostBridge::new(hub.clone(), dispatcher, popups).with_bar_anchors(anchors.clone());

    // Register a bar anchor for `kylver.tray` on DP-1.
    let mut cfg = hub.snapshot().config;
    cfg.bar.floating = true;
    cfg.bar.floating_margin_y = 12.0;
    hub.set_config(cfg);
    anchors.set_bar_zone("DP-1", Some((crate::BarEdge::Top, 52)));
    anchors.record(crate::overlay_host::BarWidgetAnchor {
        owner_id: "kylver.tray".to_owned(),
        monitor_name: "DP-1".to_owned(),
        monitor_global_id: Some(7),
        section: BarSection::Right,
        order: 2,
        rect: LogicalRect::from_array([1240.0, 12.0, 48.0, 40.0]),
        has_panel: true,
    });

    open_manage_popup(&bridge, &rx);

    switch_to_menu(&bridge, &rx);

    close_menu(&bridge, &rx);

    check_foreign_close(&bridge, &rx);

    hub.stop();
}
