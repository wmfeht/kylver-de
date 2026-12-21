// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn wave8_clipboard_pin_unpin_toggle_pin_and_clear_options_bridge() {
    let (bridge, hub, _rx) = make_bridge();

    let _ = hub.clipboard().record_text("first note", &["text/plain"]);
    let _ = hub.clipboard().record_text("second note", &["text/plain"]);
    let entries = hub.clipboard().list();
    assert_eq!(entries.len(), 2);
    let id_first = entries
        .iter()
        .find(|e| e.text.as_deref() == Some("first note"))
        .expect("first entry")
        .id
        .clone();

    let pin_res = bridge
        .clipboard_call("test.clip", "pin", json!({ "id": id_first }))
        .expect("clipboard.pin");
    assert_eq!(pin_res["ok"], json!(true));
    assert_eq!(pin_res["pinned"], json!(true));

    // clear(false) preserves pinned entry and removes unpinned entry.
    let clear_unpinned = bridge
        .clipboard_call("test.clip", "clear", json!({ "include_pinned": false }))
        .expect("clipboard.clear(false)");
    assert_eq!(clear_unpinned["ok"], json!(true));
    assert_eq!(clear_unpinned["include_pinned"], json!(false));
    let remaining = hub.clipboard().list();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, id_first);
    assert!(remaining[0].pinned);

    // toggle_pin flips true -> false -> true, and unpin sets false.
    let toggle_off = bridge
        .clipboard_call("test.clip", "toggle_pin", json!(id_first))
        .expect("clipboard.toggle_pin off");
    assert_eq!(toggle_off["pinned"], json!(false));
    let toggle_on = bridge
        .clipboard_call("test.clip", "toggle_pin", json!(id_first))
        .expect("clipboard.toggle_pin on");
    assert_eq!(toggle_on["pinned"], json!(true));
    let unpin_res = bridge
        .clipboard_call("test.clip", "unpin", json!(id_first))
        .expect("clipboard.unpin");
    assert_eq!(unpin_res["pinned"], json!(false));

    // Re-pin then clear(true) wipes everything including pinned.
    bridge
        .clipboard_call("test.clip", "pin", json!(id_first))
        .expect("re-pin");
    let clear_all = bridge
        .clipboard_call("test.clip", "clear", json!(true))
        .expect("clipboard.clear(true)");
    assert_eq!(clear_all["include_pinned"], json!(true));
    assert!(hub.clipboard().list().is_empty());

    // Non-boolean include_pinned is rejected.
    assert!(
        bridge
            .clipboard_call("test.clip", "clear", json!("yes"))
            .is_err()
    );

    hub.stop();
}

fn check_custom_flags(custom: &Value) {
    assert_eq!(custom["is_user"], json!(true));
    assert_eq!(custom["deletable"], json!(true));
    assert_eq!(custom["palette"]["background"], json!("#1c1418"));
}

fn check_stock_flags(stock: &Value) {
    assert_eq!(stock["is_stock"], json!(true));
    assert_eq!(stock["is_active"], json!(true));
    assert_eq!(stock["deletable"], json!(false));
}

fn check_light_contrast(light: &Value, stock: &Value) {
    assert_ne!(
        light["palette"]["background"],
        stock["palette"]["background"]
    );
    assert_ne!(
        light["palette"]["foreground"],
        stock["palette"]["foreground"]
    );
}

fn check_custom_palette(
    launcher_palettes: &std::collections::BTreeMap<
        String,
        kylver_services::theme::ThemePaletteSummary,
    >,
) {
    // Launcher snapshot carries matching palette previews for dark, light, and custom themes.

    assert_eq!(
        launcher_palettes
            .get("my-sunset")
            .map(|p| p.background.as_str()),
        Some("#1c1418")
    );
    assert_eq!(
        launcher_palettes
            .get("my-sunset")
            .map(|p| p.accent.as_str()),
        Some("#e87a5d")
    );
}

fn check_theme_catalog(bridge: &RealHostBridge, hub: &ServiceHub) {
    // 1. theme.list returns rich ThemeEntry objects including stock + user themes.
    let list = bridge
        .theme_call("test.theme", "list", Value::Null)
        .expect("theme.list");
    let entries = list.as_array().expect("list array");
    let custom = entries
        .iter()
        .find(|e| e["slug"] == "my-sunset")
        .expect("custom my-sunset entry");
    check_custom_flags(custom);

    assert_eq!(custom["palette"]["accent"], json!("#e87a5d"));
    assert!(custom["palette"]["foreground"].as_str().is_some());
    assert!(custom["palette"]["lighter_background"].as_str().is_some());

    let stock = entries
        .iter()
        .find(|e| e["slug"] == "tokyo-night")
        .expect("stock tokyo-night entry");
    check_stock_flags(stock);

    assert_eq!(stock["palette"]["background"], json!("#1a1b26"));
    assert_eq!(stock["palette"]["foreground"], json!("#c0caf5"));
    assert_eq!(stock["palette"]["accent"], json!("#7aa2f7"));

    let light = entries
        .iter()
        .find(|e| e["slug"] == "kylver-light")
        .expect("stock kylver-light entry");
    assert_eq!(light["is_light"], json!(true));
    assert_eq!(light["is_stock"], json!(true));
    check_light_contrast(light, stock);

    let launcher_palettes = &hub.snapshot().launcher.theme_palettes;
    check_custom_palette(launcher_palettes);

    assert_eq!(
        launcher_palettes
            .get("tokyo-night")
            .map(|p| p.background.as_str()),
        Some("#1a1b26")
    );
    assert_eq!(
        launcher_palettes
            .get("kylver-light")
            .map(|p| p.background.as_str()),
        light["palette"]["background"].as_str()
    );
}

fn check_preview(preview: &Value) {
    assert_eq!(preview["ok"], json!(true));
    assert_eq!(preview["preset"], json!("nord"));
    assert_eq!(preview["previewing"], json!(true));
}

fn check_revert(reverted: &Value) {
    assert_eq!(reverted["ok"], json!(true));
    assert_eq!(reverted["preset"], json!("tokyo-night"));
    assert_eq!(reverted["previewing"], json!(false));
}

fn check_removal(bridge: &RealHostBridge, user_theme_file: &Path) {
    // 5. theme.remove deletes inactive user theme and rejects stock/traversal slugs.
    assert!(
        bridge
            .theme_call("test.theme", "remove", json!("tokyo-night"))
            .is_err()
    );
    assert!(
        bridge
            .theme_call("test.theme", "remove", json!("../escape"))
            .is_err()
    );
    let removed = bridge
        .theme_call("test.theme", "remove", json!("my-sunset"))
        .expect("theme.remove(my-sunset)");
    assert_eq!(removed["ok"], json!(true));
    assert!(!user_theme_file.exists());
}

#[test]
fn wave8_theme_list_current_preview_colors_revert_and_remove_bridge() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = kylver_services::ServicePaths::in_dir(tmp.path());
    let user_themes_dir = tmp.path().join("config/themes");
    std::fs::create_dir_all(&user_themes_dir).expect("mkdir user themes");
    let user_theme_file = user_themes_dir.join("my-sunset.toml");
    std::fs::write(
        &user_theme_file,
        r##"
name = "My Sunset"
is_light = false

[surface]
base = "#1c1418"
accent = "#e87a5d"
"##,
    )
    .expect("write user theme");
    let user_theme_toml = tmp.path().join("config/theme.toml");
    std::fs::write(&user_theme_toml, "preset = \"tokyo-night\"\n").expect("write theme.toml");

    let hub = ServiceHub::with_paths(paths);
    let (tx, rx) = mpsc::channel();
    let bridge = RealHostBridge::new(
        hub.clone(),
        ShellDispatcher::from_mpsc(tx),
        Arc::new(Mutex::new(PopupCoordinator::new())),
    )
    .with_offline_io_sandbox(true);

    check_theme_catalog(&bridge, &hub);

    // 2. theme.current returns committed ThemeCurrentInfo.
    let current = bridge
        .theme_call("test.theme", "current", Value::Null)
        .expect("theme.current");
    assert_eq!(current["slug"], json!("tokyo-night"));
    assert_eq!(current["is_light"], json!(false));

    // 3. theme.preview_colors("nord") previews in-memory without writing theme.toml.
    let preview = bridge
        .theme_call("test.theme", "preview_colors", json!("nord"))
        .expect("theme.preview_colors(nord)");
    check_preview(&preview);

    assert_eq!(hub.snapshot().theme.active_preset, "nord");
    assert_eq!(
        std::fs::read_to_string(&user_theme_toml).expect("read theme.toml"),
        "preset = \"tokyo-night\"\n"
    );
    assert!(
        rx.try_iter()
            .any(|a| matches!(a, ShellAction::RequestRedraw)),
        "preview_colors must dispatch RequestRedraw"
    );

    // 4. theme.preview_colors(null) reverts cleanly to committed theme.
    let reverted = bridge
        .theme_call("test.theme", "preview_colors", Value::Null)
        .expect("theme.preview_colors(nil)");
    check_revert(&reverted);

    assert_eq!(hub.snapshot().theme.active_preset, "tokyo-night");
    assert!(
        rx.try_iter()
            .any(|a| matches!(a, ShellAction::RequestRedraw)),
        "preview_colors revert must dispatch RequestRedraw"
    );

    check_removal(&bridge, &user_theme_file);

    hub.stop();
}

fn seed_vpns(hub: &ServiceHub) {
    let mut net = hub.network().snapshot();
    net.vpns = vec![
        kylver_services::network::VpnConnection {
            uuid: "11111111-1111-1111-1111-111111111111".to_owned(),
            name: "Work WireGuard".to_owned(),
            vpn_type: "wireguard".to_owned(),
            active: true,
            state: kylver_services::network::NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
            settings_path: Some("/org/freedesktop/NetworkManager/Settings/1".to_owned()),
            active_path: Some("/org/freedesktop/NetworkManager/ActiveConnection/1".to_owned()),
        },
        kylver_services::network::VpnConnection {
            uuid: "22222222-2222-2222-2222-222222222222".to_owned(),
            name: "Home OpenVPN".to_owned(),
            vpn_type: "vpn".to_owned(),
            active: false,
            state: kylver_services::network::NM_ACTIVE_CONNECTION_STATE_UNKNOWN,
            settings_path: Some("/org/freedesktop/NetworkManager/Settings/2".to_owned()),
            active_path: None,
        },
    ];
    net.active_vpn = Some("Work WireGuard".to_owned());
    hub.network().set_snapshot(net);
    hub.sync_service_snapshots();
}

fn check_active_vpn(arr: &[Value]) {
    assert_eq!(arr[0]["name"], json!("Work WireGuard"));
    assert_eq!(arr[0]["vpn_type"], json!("wireguard"));
    assert_eq!(arr[0]["active"], json!(true));
}

fn check_vpn_errors(bridge: &RealHostBridge) {
    // Unknown/unsafe VPN returns InvalidArgument; inactive disconnect returns InvalidArgument;
    // valid VPN in offline/sandbox mode returns OperationFailed synchronously.
    assert!(matches!(
        bridge.network_call("test.net", "vpn_connect", json!("nonexistent")),
        Err(HostError::InvalidArgument(_))
    ));
    assert!(matches!(
        bridge.network_call("test.net", "vpn_disconnect", json!("Home OpenVPN")),
        Err(HostError::InvalidArgument(_))
    ));
    assert!(matches!(
        bridge.network_call("test.net", "vpn_connect", json!("Home OpenVPN")),
        Err(HostError::OperationFailed(_))
    ));
    assert!(matches!(
        bridge.network_call("test.net", "vpn_disconnect", json!("Work WireGuard")),
        Err(HostError::OperationFailed(_))
    ));
}

#[test]
fn wave8_network_vpn_list_connect_and_disconnect_bridge() {
    let (bridge, hub, _rx) = make_bridge();

    seed_vpns(&hub);

    let vpn_list = bridge
        .network_call("test.net", "vpn_list", Value::Null)
        .expect("network.vpn_list");
    let arr = vpn_list.as_array().expect("vpn array");
    assert_eq!(arr.len(), 2);
    check_active_vpn(arr);

    assert_eq!(arr[1]["name"], json!("Home OpenVPN"));
    assert_eq!(arr[1]["active"], json!(false));

    check_vpn_errors(&bridge);

    // When NetworkManager is available and not sandboxed, vpn_connect/vpn_disconnect resolve
    // synchronously and spawn async work immediately without blocking the UI thread.
    let mut live_net = hub.network().snapshot();
    live_net.available = true;
    hub.network().set_snapshot(live_net);
    hub.sync_service_snapshots();
    let (tx_live, _rx_live) = mpsc::channel();
    let live_bridge = RealHostBridge::new(
        hub.clone(),
        ShellDispatcher::from_mpsc(tx_live),
        Arc::new(Mutex::new(PopupCoordinator::new())),
    );
    let connect_res = live_bridge
        .network_call("test.net", "vpn_connect", json!("Home OpenVPN"))
        .expect("live vpn_connect returns pending immediately");
    assert_eq!(
        connect_res,
        json!({
            "ok": true,
            "uuid": "22222222-2222-2222-2222-222222222222",
            "pending": true,
        })
    );
    let disconnect_res = live_bridge
        .network_call("test.net", "vpn_disconnect", json!("Work WireGuard"))
        .expect("live vpn_disconnect returns pending immediately");
    assert_eq!(
        disconnect_res,
        json!({
            "ok": true,
            "uuid": "11111111-1111-1111-1111-111111111111",
            "pending": true,
        })
    );

    // `try_block_on_timeout` must bound stalled futures and report a timeout error.
    let timeout_err = live_bridge
        .try_block_on_timeout(Duration::from_millis(25), "test.stalled", async {
            tokio::time::sleep(Duration::from_secs(5)).await;
        })
        .expect_err("stalled future must time out cleanly");
    assert!(
        matches!(timeout_err, HostError::OperationFailed(ref msg) if msg.contains("timed out")),
        "expected timeout OperationFailed, got {timeout_err:?}"
    );

    hub.stop();
}

#[test]
fn wallpaper_dirs_open_folder_and_choose_image_bridge() {
    let dir = TempDir::new().expect("tempdir");
    let custom_cfg = dir.path().join("custom-cfg/kylver/wallpapers");
    let custom_pics = dir.path().join("CustomPictures/Wallpapers");
    let mut paths = kylver_services::ServicePaths::in_dir(dir.path());
    paths.wallpaper_dirs = vec![
        custom_cfg.clone(),
        custom_pics.clone(),
        PathBuf::from(kylver_services::SYSTEM_WALLPAPERS_DIR),
    ];
    let hub = ServiceHub::with_paths(paths);
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true);

    let info = bridge
        .theme_call("kylver.wallpaper-picker", "wallpaper_dirs", Value::Null)
        .expect("wallpaper_dirs");
    assert_eq!(info["primary_dir"], json!(custom_cfg.to_string_lossy()));
    assert_eq!(
        info["user_dirs"],
        json!([custom_cfg.to_string_lossy(), custom_pics.to_string_lossy()])
    );
    assert_eq!(info["can_open_folder"], json!(true));
    assert_eq!(info["can_choose_image"], json!(false));

    // choose_wallpaper_image degrades cleanly when portal/bus is unavailable.
    let choose = bridge
        .theme_call(
            "kylver.wallpaper-picker",
            "choose_wallpaper_image",
            Value::Null,
        )
        .expect("choose_wallpaper_image");
    assert_eq!(choose["ok"], json!(false));
    assert_eq!(choose["reason"], json!("portal_unavailable"));

    // open_wallpaper_folder creates the primary user directory and dispatches OpenFile.
    assert!(!custom_cfg.exists());
    let open = bridge
        .theme_call(
            "kylver.wallpaper-picker",
            "open_wallpaper_folder",
            Value::Null,
        )
        .expect("open_wallpaper_folder");
    assert_eq!(open["ok"], json!(true));
    assert!(custom_cfg.is_dir());
    assert_eq!(
        rx.try_recv().expect("OpenFile action"),
        ShellAction::OpenFile(custom_cfg.to_string_lossy().into_owned())
    );

    hub.stop();
}
