// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn parses_sni_service_keys_and_filters_visible_items() {
    assert_eq!(
        parse_sni_service_key("/StatusNotifierItem", Some(":1.42")),
        Some((":1.42".to_owned(), "/StatusNotifierItem".to_owned()))
    );
    assert_eq!(
        parse_sni_service_key("org.foo.App/CustomPath", None),
        Some(("org.foo.App".to_owned(), "/CustomPath".to_owned()))
    );
    assert_eq!(
        parse_sni_service_key("org.foo.App", None),
        Some(("org.foo.App".to_owned(), SNI_DEFAULT_PATH.to_owned()))
    );
    assert_eq!(parse_sni_service_key("", None), None);

    let items = [
        tray_item(":1.1", "steam", "Steam", TrayStatus::Active),
        tray_item(":1.2", "nm-applet", "Network", TrayStatus::Active),
        tray_item(":1.3", "hidden", "Hidden", TrayStatus::Passive),
    ];
    let visible = filter_visible_items(&items, true);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].id, "steam");
}

#[test]
fn encodes_and_caches_argb32_pixmap_as_valid_png() {
    let dir = tempfile::tempdir().expect("tempdir");
    // 2x2 opaque red ARGB32 pixels (A=255, R=255, G=0, B=0).
    let argb: Vec<u8> = [255u8, 255, 0, 0].repeat(4);
    let png_path = cache_pixmap_png(dir.path(), 2, 2, &argb).expect("cache pixmap");
    assert!(png_path.is_file());

    let decoded = image::open(&png_path)
        .expect("decode cached png")
        .to_rgba8();
    assert_eq!(decoded.dimensions(), (2, 2));
    assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 255]);
}

#[test]
fn empty_cache_dir_rejects_pixmap_caching_without_touching_cwd() {
    let entry = (2, 2, [255u8, 12, 34, 56].repeat(4));
    let hash = pixmap::ArgbPixmap::from(&entry)
        .complete()
        .expect("valid pixmap")
        .fnv1a_128_pixmap_hash();
    let cwd_candidate = PathBuf::from(format!("{hash}.png"));
    assert!(!cwd_candidate.exists());

    let err = cache_pixmap_png(Path::new(""), 2, 2, &entry.2);
    assert!(err.is_err(), "empty cache_dir must reject caching");
    assert!(
        !cwd_candidate.exists(),
        "empty cache_dir must not write PNG into CWD"
    );
}

#[test]
fn parses_dbusmenu_tree_recursively() {
    let mut child_props = HashMap::new();
    child_props.insert(
        "label".to_owned(),
        OwnedValue::from(zbus::zvariant::Str::from("Quit")),
    );
    child_props.insert("enabled".to_owned(), OwnedValue::from(true));

    let child_node = zbus::zvariant::StructureBuilder::new()
        .add_field(42i32)
        .add_field(child_props)
        .add_field(Vec::<Value<'_>>::new())
        .build()
        .expect("child struct");

    let root: RawDbusMenuNode = (
        0,
        HashMap::new(),
        vec![OwnedValue::try_from(Value::Structure(child_node)).expect("owned child")],
    );
    let parsed = parse_dbusmenu_node(&root);
    assert_eq!(parsed.id, 0);
    assert_eq!(parsed.children.len(), 1);
    assert_eq!(parsed.children[0].id, 42);
    assert_eq!(parsed.children[0].label, "Quit");
    assert!(parsed.children[0].enabled);
}

#[test]
fn argb32_to_rgba8888_preserves_channels_and_straight_alpha() {
    // Network-byte-order ARGB32 pixels:
    // pixel 0: A=0x80 (128), R=0xFE (254), G=0x64 (100), B=0x10 (16)
    // pixel 1: A=0xFF (255), R=0x22 (34),  G=0xAA (170), B=0xEE (238)
    // pixel 2: A=0x00 (0),   R=0x00 (0),   G=0x00 (0),   B=0x00 (0)
    // pixel 3: A=0x40 (64),  R=0x12 (18),  G=0x34 (52),  B=0x56 (86)
    let argb = vec![
        0x80, 0xFE, 0x64, 0x10, 0xFF, 0x22, 0xAA, 0xEE, 0x00, 0x00, 0x00, 0x00, 0x40, 0x12, 0x34,
        0x56,
    ];
    let rgba = argb32_to_rgba8888(&argb);
    assert_eq!(
        rgba,
        vec![
            0xFE, 0x64, 0x10, 0x80, 0x22, 0xAA, 0xEE, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x12, 0x34,
            0x56, 0x40,
        ]
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let png_path = cache_pixmap_png(dir.path(), 2, 2, &argb).expect("cache pixmap");
    let decoded = image::open(&png_path)
        .expect("decode cached png")
        .to_rgba8();
    assert_eq!(decoded.dimensions(), (2, 2));
    assert_eq!(decoded.get_pixel(0, 0).0, [0xFE, 0x64, 0x10, 0x80]);
    assert_eq!(decoded.get_pixel(1, 0).0, [0x22, 0xAA, 0xEE, 0xFF]);
    assert_eq!(decoded.get_pixel(0, 1).0, [0x00, 0x00, 0x00, 0x00]);
    assert_eq!(decoded.get_pixel(1, 1).0, [0x12, 0x34, 0x56, 0x40]);
}

#[test]
fn select_best_pixmap_entry_prefers_complete_hidpi_buffer() {
    let make = |w: i32, h: i32| (w, h, vec![0xFFu8; (w * h * 4) as usize]);
    let truncated_48 = (48, 48, vec![0xFFu8; 64]);

    let list = vec![
        make(16, 16),
        make(32, 32),
        truncated_48,
        make(64, 64),
        make(128, 128),
    ];
    let best = select_best_pixmap_entry(&list).expect("best pixmap");
    assert_eq!(
        (best.0, best.1),
        (64, 64),
        "must skip truncated 48x48 and pick smallest complete >= 48px"
    );

    let small_only = vec![make(16, 16), make(24, 24), make(32, 32)];
    let best_small = select_best_pixmap_entry(&small_only).expect("best small");
    assert_eq!(
        (best_small.0, best_small.1),
        (32, 32),
        "when all pixmaps are < 48px, must pick the largest"
    );
}

#[test]
fn resolve_sni_icon_handles_theme_path_svg_svgz_xpm_fallback_and_dynamic_pixmap_updates() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let theme_dir = tmp.path().join("app-theme");
    let xdg_root = tmp.path().join("xdg-icons");
    let cache_dir = tmp.path().join("cache");
    std::fs::create_dir_all(&theme_dir).expect("mkdir theme_dir");
    std::fs::create_dir_all(xdg_root.join("hicolor/scalable/status")).expect("mkdir status");

    // 1. App-supplied IconThemePath with .svg icon takes precedence over system roots.
    let app_svg = theme_dir.join("discord-tray.svg");
    std::fs::write(
        &app_svg,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="10" fill="#5865F2"/></svg>"##,
    )
    .expect("write app svg");

    let resolved_svg = resolve_sni_icon(
        &SniIconInput {
            status: TrayStatus::Active,
            icon_name: Some("discord-tray"),
            icon_theme_path: Some(&format!("file://{}", theme_dir.display())),
            ..SniIconInput::default()
        },
        std::slice::from_ref(&xdg_root),
        &[],
        &cache_dir,
    );
    assert_eq!(
        resolved_svg.icon_path.as_deref(),
        Some(app_svg.to_string_lossy().as_ref())
    );
    assert!(!resolved_svg.is_symbolic);

    check_symbolic_svgz(&xdg_root, &cache_dir);
    check_dynamic_pixmap(&xdg_root, &cache_dir);
    // 5. NeedsAttention prefers AttentionIconPixmap over normal IconName.
    let att_pixmap = vec![(2, 2, [0xFFu8, 0xFF, 0xA0, 0x00].repeat(4))];
    let resolved_att = resolve_sni_icon(
        &SniIconInput {
            status: TrayStatus::NeedsAttention,
            icon_name: Some("discord-tray"),
            icon_theme_path: Some(&theme_dir.to_string_lossy()),
            attention_icon_pixmaps: Some(&att_pixmap),
            ..SniIconInput::default()
        },
        std::slice::from_ref(&xdg_root),
        &[],
        &cache_dir,
    );
    let att_path = resolved_att
        .icon_path
        .expect("attention pixmap must resolve");
    assert!(att_path.ends_with(".png"));
    assert_ne!(att_path, app_svg.to_string_lossy());
}

fn tray_item(bus: &str, id: &str, title: &str, status: TrayStatus) -> TrayItem {
    TrayItem {
        service_key: format!("{bus}/StatusNotifierItem"),
        bus_name: bus.to_owned(),
        owner_pid: None,
        object_path: "/StatusNotifierItem".to_owned(),
        id: id.to_owned(),
        title: title.to_owned(),
        status,
        icon_name: None,
        icon_theme_path: None,
        icon_path: None,
        is_symbolic: false,
        pixmap: None,
        tooltip_title: None,
        tooltip_description: None,
        item_is_menu: false,
        menu_path: None,
    }
}

fn check_symbolic_svgz(xdg_root: &PathBuf, cache_dir: &Path) {
    // 2. Symbolic .svgz icon is discovered and flagged as symbolic.
    let sym_svgz = xdg_root.join("hicolor/scalable/status/dropbox-symbolic.svgz");
    std::fs::write(&sym_svgz, b"\x1f\x8bplaceholder").expect("write svgz");
    let resolved_svgz = resolve_sni_icon(
        &SniIconInput {
            status: TrayStatus::Active,
            icon_name: Some("dropbox-symbolic"),
            ..SniIconInput::default()
        },
        std::slice::from_ref(xdg_root),
        &[],
        cache_dir,
    );
    assert_eq!(
        resolved_svgz.icon_path.as_deref(),
        Some(sym_svgz.to_string_lossy().as_ref())
    );
    assert!(resolved_svgz.is_symbolic);
}
fn check_dynamic_pixmap(xdg_root: &PathBuf, cache_dir: &Path) {
    // 3. Undecodable .xpm icon is ignored so SNI IconPixmap fallback succeeds instead of
    //    producing a blank placeholder square.
    let legacy_xpm = xdg_root.join("hicolor/scalable/status/legacy-app.xpm");
    std::fs::write(&legacy_xpm, b"/* XPM */").expect("write xpm");
    let pixmap_v1 = vec![(2, 2, [0xFFu8, 0x10, 0x80, 0xF0].repeat(4))];
    let resolved_v1 = resolve_sni_icon(
        &SniIconInput {
            status: TrayStatus::Active,
            icon_name: Some("legacy-app"),
            icon_pixmaps: Some(&pixmap_v1),
            ..SniIconInput::default()
        },
        std::slice::from_ref(xdg_root),
        &[],
        cache_dir,
    );
    let path_v1 = resolved_v1
        .icon_path
        .clone()
        .expect("must fall back to cached IconPixmap PNG when only .xpm exists");
    assert!(
        path_v1.ends_with(".png"),
        "expected cached PNG, got {path_v1}"
    );
    assert!(Path::new(&path_v1).is_file());

    // 4. Dynamic IconPixmap update (e.g. unread badge) produces a new content-addressed path
    //    so downstream ScaledImagePool never serves stale cached pixels.
    let pixmap_v2 = vec![(2, 2, [0xFFu8, 0xF0, 0x20, 0x20].repeat(4))];
    let resolved_v2 = resolve_sni_icon(
        &SniIconInput {
            status: TrayStatus::Active,
            icon_name: Some("legacy-app"),
            icon_pixmaps: Some(&pixmap_v2),
            ..SniIconInput::default()
        },
        std::slice::from_ref(xdg_root),
        &[],
        cache_dir,
    );
    let path_v2 = resolved_v2
        .icon_path
        .clone()
        .expect("updated IconPixmap must cache");
    assert_ne!(
        path_v1, path_v2,
        "updated IconPixmap must invalidate cache with a distinct path"
    );
    let decoded_v2 = image::open(&path_v2).expect("decode v2").to_rgba8();
    assert_eq!(decoded_v2.get_pixel(0, 0).0, [0xF0, 0x20, 0x20, 0xFF]);
}
