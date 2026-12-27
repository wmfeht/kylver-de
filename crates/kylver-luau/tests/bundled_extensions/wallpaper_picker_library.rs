// SPDX-License-Identifier: MIT

use super::*;

const MODAL_ID: &str = "kylver.wallpaper-picker";
const CFG_DIR: &str = "/tmp/custom-xdg/kylver/wallpapers";
const PICS_DIR: &str = "/tmp/custom-pics/Wallpapers";
const SYS_DIR: &str = "/usr/share/kylver/wallpapers";
const IMPORTED_PATH: &str = "/tmp/custom-xdg/kylver/wallpapers/aurora.png";

fn picker_context() -> ModalCtx {
    ModalCtx {
        corner_radius: 8.0,
        ..default_test_modal_ctx()
    }
}

struct EmptyPickerFixture<'a> {
    dirs: &'a [&'a str],
    user_dirs: &'a [&'a str],
    can_choose_image: bool,
    can_open_folder: bool,
}

fn open_empty_picker_with_caps(
    fixture: &EmptyPickerFixture<'_>,
) -> (Arc<RealisticMockHostBridge>, ExtensionManager) {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    {
        let mut s = bridge.lock_state();
        s.wallpapers = Some(Vec::new());
        s.wallpaper_dirs_info = Some(json!({
            "dirs": fixture.dirs,
            "user_dirs": fixture.user_dirs,
            "primary_dir": fixture.user_dirs.first().copied(),
            "can_choose_image": fixture.can_choose_image,
            "can_open_folder": fixture.can_open_folder
        }));
    }
    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());
    let open = mgr
        .on_modal_open(MODAL_ID, json!({}), &picker_context())
        .expect("open empty picker");
    assert!(!open.cancel);
    (bridge, mgr)
}

fn open_empty_picker(can_choose_image: bool) -> (Arc<RealisticMockHostBridge>, ExtensionManager) {
    open_empty_picker_with_caps(&EmptyPickerFixture {
        dirs: &[CFG_DIR, PICS_DIR, SYS_DIR],
        user_dirs: &[CFG_DIR, PICS_DIR],
        can_choose_image,
        can_open_folder: true,
    })
}

fn assert_theme_called(bridge: &RealisticMockHostBridge, method: &str, needle: Option<&str>) {
    let state = bridge.lock_state();
    let matched = state.service_calls.iter().any(|(ext, dom, m, params)| {
        ext == MODAL_ID
            && *dom == ServiceDomain::Theme
            && m == method
            && needle.is_none_or(|s| params.to_string().contains(s))
    });
    assert!(
        matched,
        "expected {method} call matching {needle:?}; calls={:?}",
        state.service_calls
    );
}

fn sample_entry(path: &str, filename: &str, label: &str) -> Value {
    json!({
        "path": path,
        "filename": filename,
        "label": label,
        "theme_slug": "",
        "is_user": true,
        "is_video": false,
        "is_active": false,
        "thumbnail_path": null,
        "width": 1920,
        "height": 1080,
        "file_size": 100_000
    })
}

fn collect_keys<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    let key = match node {
        ViewNode::Box { props, .. }
        | ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Button { props, .. } => props.events.key.as_deref(),
        _ => None,
    };
    if let Some(k) = key {
        out.push(k);
    }
    for child in container_children(node) {
        collect_keys(child, out);
    }
}

#[test]
fn empty_state_shows_resolved_dirs_actions_and_refreshes_on_import() {
    let (bridge, mut mgr) = open_empty_picker(true);
    let modal_ctx = picker_context();

    let empty_tree = mgr
        .render_modal(MODAL_ID, &modal_ctx)
        .expect("render empty");
    let texts = texts_in(&empty_tree);
    assert!(texts.iter().any(|t| t.contains(CFG_DIR)), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains(PICS_DIR)), "{texts:?}");
    assert!(!texts.iter().any(|t| t.contains(SYS_DIR)), "{texts:?}");

    let mut keys = Vec::new();
    collect_keys(&empty_tree, &mut keys);
    assert!(keys.contains(&"wp-empty-choose"), "{keys:?}");
    assert!(keys.contains(&"wp-empty-open-folder"), "{keys:?}");

    mgr.on_action(MODAL_ID, "choose_image", Value::Null)
        .expect("choose_image");
    mgr.on_action(MODAL_ID, "open_folder", Value::Null)
        .expect("open_folder");
    assert_theme_called(&bridge, "choose_wallpaper_image", None);
    assert_theme_called(&bridge, "open_wallpaper_folder", None);

    bridge.lock_state().wallpapers = Some(vec![
        sample_entry(
            "/tmp/custom-xdg/kylver/wallpapers/00-first.png",
            "00-first.png",
            "First",
        ),
        sample_entry(IMPORTED_PATH, "aurora.png", "Aurora"),
    ]);
    let _ = mgr.deliver_event("theme.wallpaper_imported", json!({ "path": IMPORTED_PATH }));

    let tree = mgr
        .render_modal(MODAL_ID, &modal_ctx)
        .expect("render populated");
    let mut pop_keys = Vec::new();
    collect_keys(&tree, &mut pop_keys);
    assert!(pop_keys.contains(&"wp-action:choose-image"), "{pop_keys:?}");
    assert!(pop_keys.contains(&"wp-action:open-folder"), "{pop_keys:?}");

    assert!(mgr.on_modal_key(MODAL_ID, json!({ "key": "Enter" })));
    assert_theme_called(&bridge, "set_background", Some(IMPORTED_PATH));
}

struct EmptyStateExpectation<'a> {
    title: &'a str,
    copy_needle: &'a str,
    path_needle: &'a str,
    has_choose: bool,
    has_open: bool,
}

fn assert_empty_state_render(mgr: &mut ExtensionManager, expected: &EmptyStateExpectation<'_>) {
    let tree = mgr
        .render_modal(MODAL_ID, &picker_context())
        .expect("render");
    let texts = texts_in(&tree);
    assert!(texts.contains(&expected.title), "{texts:?}");
    assert!(
        texts.iter().any(|t| t.contains(expected.copy_needle)),
        "missing {:?} in {texts:?}",
        expected.copy_needle
    );
    assert!(
        texts.iter().any(|t| t.contains(expected.path_needle)),
        "missing {:?} in {texts:?}",
        expected.path_needle
    );
    let mut keys = Vec::new();
    collect_keys(&tree, &mut keys);
    assert_eq!(
        keys.contains(&"wp-empty-choose"),
        expected.has_choose,
        "{keys:?}"
    );
    assert_eq!(
        keys.contains(&"wp-empty-open-folder"),
        expected.has_open,
        "{keys:?}"
    );
    assert!(keys.contains(&"wp-empty-close"), "{keys:?}");
}

#[test]
fn empty_state_omits_choose_image_when_portal_unavailable() {
    let (_bridge, mut mgr) = open_empty_picker(false);
    assert_empty_state_render(
        &mut mgr,
        &EmptyStateExpectation {
            title: "Wallpaper folder is empty",
            copy_needle: "Image picker unavailable",
            path_needle: CFG_DIR,
            has_choose: false,
            has_open: true,
        },
    );
}

#[test]
fn empty_state_no_folders_guides_user_with_default_path_and_keyboard_focus() {
    let (bridge, mut mgr) = open_empty_picker_with_caps(&EmptyPickerFixture {
        dirs: &[],
        user_dirs: &[],
        can_choose_image: false,
        can_open_folder: false,
    });
    assert_empty_state_render(
        &mut mgr,
        &EmptyStateExpectation {
            title: "No wallpaper folders configured",
            copy_needle: "File actions unavailable. Add an image to this folder and reopen the picker.",
            path_needle: "~/.config/kylver/wallpapers",
            has_choose: false,
            has_open: false,
        },
    );

    // Empty state must let host handle Tab focus traversal and Enter activation.
    assert!(!mgr.on_modal_key(MODAL_ID, json!({ "key": "Tab" })));
    assert!(!mgr.on_modal_key(MODAL_ID, json!({ "key": "Enter" })));
    assert!(mgr.on_modal_key(MODAL_ID, json!({ "key": "Escape" })));
    let closed = bridge.lock_state().ui_commands.iter().any(|(ext, cmd)| {
        ext == MODAL_ID
            && matches!(cmd, UiCommand::CloseModal { modal_id, .. } if modal_id.as_deref() == Some(MODAL_ID))
    });
    assert!(closed, "Escape must close empty wallpaper picker");
}

#[test]
fn empty_state_choose_image_only_omits_open_folder_and_explains() {
    let (_bridge, mut mgr) = open_empty_picker_with_caps(&EmptyPickerFixture {
        dirs: &[CFG_DIR],
        user_dirs: &[CFG_DIR],
        can_choose_image: true,
        can_open_folder: false,
    });
    assert_empty_state_render(
        &mut mgr,
        &EmptyStateExpectation {
            title: "Wallpaper folder is empty",
            copy_needle: "Folder opening unavailable",
            path_needle: CFG_DIR,
            has_choose: true,
            has_open: false,
        },
    );
}
