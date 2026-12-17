// SPDX-License-Identifier: MIT

use super::*;

use kylver_luau::ImageFit;

fn tray_manager() -> (ExtensionManager, Arc<RealisticMockHostBridge>) {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(host.clone());
    mgr.load_extension_dir(
        &bundled_extensions_dir().join("kylver.tray"),
        ManifestSource::Bundled,
    )
    .expect("load tray");
    mgr.deliver_event(
        "tray.changed",
        json!({"items": [
            {"id":"same", "service_key":":1.1/sni", "title":"First"},
            {"id":"same", "service_key":":1.2/sni", "title":"Second"}
        ]}),
    );
    (mgr, host)
}

fn instance<'a>(node: &'a ViewNode, title: &str) -> Option<&'a kylver_luau::ActionBinding> {
    if let ViewNode::Row { props, .. } | ViewNode::Box { props, .. } = node
        && props.events.a11y_label.as_deref() == Some(title)
    {
        return Some(&props.events);
    }
    container_children(node)
        .iter()
        .find_map(|child| instance(child, title))
}

#[test]
fn overflow_activation_and_native_scroll_target_the_selected_service() {
    let (mut mgr, host) = tray_manager();
    let panel = mgr
        .render_panel("kylver.tray", &default_test_panel_ctx("manage"))
        .expect("manager");
    let action = instance(&panel, "Second")
        .and_then(|app| app.on_press.as_ref())
        .expect("second app");
    let payload = action.payload.clone().expect("activation target");
    mgr.dispatch_action("kylver.tray", &action.handler, payload)
        .expect("activate");
    assert_tray_call(&host, "activate", ":1.2/sni");

    let ctx = MonitorCtx {
        height: 540,
        vertical: true,
        bar_position: "left".into(),
        available_bar_span: Some(520.0),
        ..default_test_monitor_ctx(false)
    };
    set_hover(&mut mgr, &ctx, true);
    let bar = mgr.render_bar("kylver.tray", &ctx).expect("drawer");
    let wheel = instance(&bar, "First")
        .and_then(|app| app.on_wheel.as_ref())
        .expect("native scroll binding");
    let mut payload = wheel.payload.clone().expect("wheel target");
    payload["steps_y"] = json!(1);
    mgr.dispatch_action("kylver.tray", &wheel.handler, payload)
        .expect("scroll");
    assert_tray_call(&host, "scroll", ":1.1/sni");
}

fn assert_tray_call(host: &RealisticMockHostBridge, method: &str, service: &str) {
    let state = host.lock_state();
    let (_, domain, call, args) = state.service_calls.last().expect("tray call");
    assert_eq!(*domain, ServiceDomain::Tray);
    assert_eq!(call, method);
    assert_eq!(args[0], service);
}

#[test]
fn vertical_chevron_points_up_to_expand_and_down_to_collapse() {
    let (mut mgr, _) = tray_manager();
    for edge in ["left", "right"] {
        let ctx = MonitorCtx {
            vertical: true,
            bar_position: edge.into(),
            ..default_test_monitor_ctx(false)
        };
        for (open, expected) in [(false, "chevron-up"), (true, "chevron-down")] {
            set_hover(&mut mgr, &ctx, open);
            let bar = mgr.render_bar("kylver.tray", &ctx).expect("tray");
            let glyph = container_children(&bar).iter().find_map(|node| match node {
                ViewNode::BarIconButton { glyph, .. } => glyph.as_deref(),
                _ => None,
            });
            assert_eq!(glyph, Some(expected), "{edge} open={open}");
        }
    }
}

#[test]
fn kylver_tray_renders_svg_symbolic_and_pixmap_icons_in_bar_and_manage_panel() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "load errors: {errs:?}");
    let tray_items = icon_items();
    mgr.deliver_event("tray.changed", json!({ "items": tray_items }));
    let monitor_ctx = MonitorCtx {
        bar_thickness: 30.0,
        ..default_test_monitor_ctx(false)
    };
    set_hover(&mut mgr, &monitor_ctx, true);
    let bar_tree = mgr
        .render_bar("kylver.tray", &monitor_ctx)
        .expect("tray bar must render");
    assert_not_error_badge("kylver.tray", &bar_tree);

    let panel_ctx = PanelCtx {
        panel_id: Some("manage".to_owned()),
        width: 276.0,
        max_height: 400.0,
        ..PanelCtx::default()
    };
    let manage_tree = mgr
        .render_panel("kylver.tray", &panel_ctx)
        .expect("tray manage panel must render");
    assert_not_error_badge("kylver.tray", &manage_tree);
    assert_tray_icons("bar", &bar_tree, 19.0);
    assert_tray_icons("manage", &manage_tree, 18.0);
}

fn icon_items() -> Value {
    json!([
        {
            "service_key": ":1.42/StatusNotifierItem",
            "bus_name": ":1.42",
            "object_path": "/StatusNotifierItem",
            "id": "discord",
            "title": "Discord",
            "status": "active",
            "icon_name": "discord",
            "icon_path": "/usr/share/icons/hicolor/scalable/apps/discord.svg",
            "is_symbolic": false,
            "tooltip_title": "Discord"
        },
        {
            "service_key": ":1.43/StatusNotifierItem",
            "bus_name": ":1.43",
            "object_path": "/StatusNotifierItem",
            "id": "dropbox",
            "title": "Dropbox",
            "status": "active",
            "icon_name": "dropboxstatus-idle-symbolic",
            "icon_path": "/usr/share/icons/Papirus-Dark/symbolic/status/dropbox-symbolic.svg",
            "is_symbolic": true,
            "tooltip_title": "Dropbox"
        },
        {
            "service_key": ":1.44/StatusNotifierItem",
            "bus_name": ":1.44",
            "object_path": "/StatusNotifierItem",
            "id": "steam",
            "title": "Steam",
            "status": "active",
            "icon_path": "/home/user/.cache/kylver/tray-icons/0123456789abcdef.png",
            "is_symbolic": false,
            "tooltip_title": "Steam"
        }
    ])
}

type ImageSpec<'a> = (
    &'a str,
    bool,
    Option<&'a str>,
    ImageFit,
    Option<f32>,
    Option<f32>,
);

fn collect_image_specs<'a>(node: &'a ViewNode, out: &mut Vec<ImageSpec<'a>>) {
    if let ViewNode::Image {
        props,
        source,
        width,
        height,
        symbolic_tint,
        fit,
        ..
    } = node
    {
        out.push((
            source.as_str(),
            *symbolic_tint,
            props.style.color.as_deref(),
            *fit,
            *width,
            *height,
        ));
    }
    for child in container_children(node) {
        collect_image_specs(child, out);
    }
}

fn assert_tray_icons(surface_name: &str, tree: &ViewNode, expected_size: f32) {
    let mut imgs = Vec::new();
    collect_image_specs(tree, &mut imgs);
    assert_eq!(
        imgs.len(),
        3,
        "expected all 3 third-party tray icon images in {surface_name}, got {imgs:?}"
    );

    assert_svg_icons(surface_name, &imgs, expected_size);

    assert!(
        imgs.contains(&(
            "/home/user/.cache/kylver/tray-icons/0123456789abcdef.png",
            false,
            None,
            ImageFit::Contain,
            Some(expected_size),
            Some(expected_size),
        )),
        "missing IconPixmap cached .png icon in {surface_name}: {imgs:?}"
    );
}

fn assert_svg_icons(surface_name: &str, imgs: &[ImageSpec<'_>], expected_size: f32) {
    assert!(
        imgs.contains(&(
            "/usr/share/icons/hicolor/scalable/apps/discord.svg",
            false,
            None,
            ImageFit::Contain,
            Some(expected_size),
            Some(expected_size),
        )),
        "missing color .svg icon in {surface_name}: {imgs:?}"
    );
    assert!(
        imgs.contains(&(
            "/usr/share/icons/Papirus-Dark/symbolic/status/dropbox-symbolic.svg",
            true,
            Some("bar.fg"),
            ImageFit::Contain,
            Some(expected_size),
            Some(expected_size),
        )),
        "missing symbolic .svg icon with bar.fg tint in {surface_name}: {imgs:?}"
    );
}

#[test]
fn kylver_tray_popup_lifecycle_closes_popups_on_fallback_activation_and_item_removal() {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(host.clone());
    let errors = mgr.discover_and_load();
    assert!(
        errors.is_empty(),
        "bundled extensions failed to load: {errors:?}"
    );

    hover_drawer(&mut mgr, &host);
    toggle_manage(&mut mgr, &host);
    fallback_menu(&mut mgr, &host);
    activate_item(&mut mgr, &host);
    passive_item(&mut mgr, &host);
    removed_item(&mut mgr, &host);
}

fn set_hover(mgr: &mut ExtensionManager, ctx: &MonitorCtx, hovered: bool) {
    mgr.dispatch_action(
        "kylver.tray",
        "hover_change",
        json!({ "monitor": ctx.monitor_name, "hovered": hovered }),
    )
    .expect("hover_change");
}

fn hover_drawer(mgr: &mut ExtensionManager, host: &RealisticMockHostBridge) {
    let monitor_ctx = default_test_monitor_ctx(false);

    // 1. Hovering the tray drawer on/off must emit zero popup commands.
    host.lock_state().ui_commands.clear();
    set_hover(mgr, &monitor_ctx, true);
    let _ = mgr
        .render_bar("kylver.tray", &monitor_ctx)
        .expect("render hovered tray");
    set_hover(mgr, &monitor_ctx, false);
    assert!(
        host.lock_state().ui_commands.is_empty(),
        "hovering tray drawer must never emit open/close popup commands"
    );
}

fn toggle_manage(mgr: &mut ExtensionManager, host: &RealisticMockHostBridge) {
    // 2. toggle_manage opens with monitor, and toggling again closes cleanly.
    mgr.dispatch_action("kylver.tray", "toggle_manage", json!({ "monitor": "DP-1" }))
        .expect("open manage");
    assert_eq!(
        host.lock_state().ui_commands.last(),
        Some(&(
            "kylver.tray".to_owned(),
            UiCommand::OpenPopup {
                popup_id: Some("manage".to_owned()),
                monitor: Some("DP-1".to_owned()),
            }
        ))
    );
    mgr.dispatch_action("kylver.tray", "toggle_manage", json!({ "monitor": "DP-1" }))
        .expect("close manage");
    assert_eq!(
        host.lock_state().ui_commands.last(),
        Some(&(
            "kylver.tray".to_owned(),
            UiCommand::ClosePopup {
                popup_id: Some("manage".to_owned()),
            }
        ))
    );
}

fn fallback_menu(mgr: &mut ExtensionManager, host: &RealisticMockHostBridge) {
    // 3. Fallback context menu (has_menu = false) while `manage` is open must close `manage`
    //    before invoking `context_menu_fallback`.
    mgr.dispatch_action("kylver.tray", "toggle_manage", json!({ "monitor": "DP-1" }))
        .expect("re-open manage");
    host.lock_state().ui_commands.clear();
    mgr.dispatch_action(
        "kylver.tray",
        "item_context_menu",
        json!({
            "id": ":1.99/StatusNotifierItem",
            "item_id": "steam",
            "title": "Steam",
            "has_menu": false,
            "monitor": "DP-1"
        }),
    )
    .expect("fallback context menu");
    assert_only_close(
        host,
        "manage",
        "fallback context menu must close any previously open tray popup",
    );
}

fn activate_item(mgr: &mut ExtensionManager, host: &RealisticMockHostBridge) {
    // 4. Left-clicking an item (`item_activate` with only_menu=false) while `manage` is open
    //    must close `manage` before activating the application.
    mgr.dispatch_action("kylver.tray", "toggle_manage", json!({ "monitor": "DP-1" }))
        .expect("open manage before activate");
    host.lock_state().ui_commands.clear();
    mgr.dispatch_action(
        "kylver.tray",
        "item_activate",
        json!({
            "id": ":1.42/StatusNotifierItem",
            "item_id": "discord",
            "title": "Discord",
            "only_menu": false,
            "has_menu": true,
            "monitor": "DP-1"
        }),
    )
    .expect("activate tray item");
    assert_only_close(
        host,
        "manage",
        "activating a tray item must close any open tray popup",
    );
}

fn passive_item(mgr: &mut ExtensionManager, host: &RealisticMockHostBridge) {
    // 5. DBusMenu opened for Discord must close automatically if Discord transitions to Passive
    //    or disappears from tray items.
    host.lock_state().ui_commands.clear();

    open_discord_menu(mgr, "open discord dbusmenu");

    assert_eq!(
        host.lock_state().ui_commands.last(),
        Some(&(
            "kylver.tray".to_owned(),
            UiCommand::OpenPopup {
                popup_id: Some("dbusmenu".to_owned()),
                monitor: Some("DP-1".to_owned()),
            }
        ))
    );

    host.lock_state().ui_commands.clear();
    mgr.deliver_event(
        "tray.changed",
        json!({
            "items": [{
                "service_key": ":1.42/StatusNotifierItem",
                "id": "discord",
                "title": "Discord",
                "status": "Passive",
                "has_menu": true
            }]
        }),
    );
    assert_only_close(
        host,
        "dbusmenu",
        "item transitioning to Passive must close its open DBusMenu popup",
    );
}

fn removed_item(mgr: &mut ExtensionManager, host: &RealisticMockHostBridge) {
    // Also verify complete removal closes an open DBusMenu popup.
    mgr.deliver_event(
        "tray.changed",
        json!({
            "items": [{
                "service_key": ":1.42/StatusNotifierItem",
                "id": "discord",
                "title": "Discord",
                "status": "Active",
                "has_menu": true
            }]
        }),
    );

    open_discord_menu(mgr, "reopen discord dbusmenu");

    host.lock_state().ui_commands.clear();
    mgr.deliver_event("tray.changed", json!({ "items": [] }));
    assert_only_close(
        host,
        "dbusmenu",
        "item disappearing while DBusMenu is open must close its popup",
    );
}

fn open_discord_menu(mgr: &mut ExtensionManager, message: &str) {
    mgr.dispatch_action(
        "kylver.tray",
        "item_context_menu",
        json!({
            "id": ":1.42/StatusNotifierItem",
            "item_id": "discord",
            "title": "Discord",
            "has_menu": true,
            "monitor": "DP-1"
        }),
    )
    .expect(message);
}

fn assert_only_close(host: &RealisticMockHostBridge, popup_id: &str, message: &str) {
    assert_eq!(
        host.lock_state().ui_commands,
        vec![(
            "kylver.tray".to_owned(),
            UiCommand::ClosePopup {
                popup_id: Some(popup_id.to_owned()),
            }
        )],
        "{message}"
    );
}
