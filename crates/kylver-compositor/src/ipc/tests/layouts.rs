// SPDX-License-Identifier: MIT

use super::*;

use kylver_core::Size;
use smithay::reexports::wayland_server::Display;

fn write_custom_layout(layouts_dir: &Path) {
    let custom_dir = layouts_dir.join("test-grid");
    fs::create_dir_all(&custom_dir).expect("create custom layout dir");
    fs::write(
        custom_dir.join("manifest.toml"),
        "id = \"user.test-grid\"\nname = \"Test Grid\"\nversion = \"0.2.0\"\nkind = \"layout\"\nentry = \"layout.luau\"\nicon = \"layout-grid\"\nfocus_policy = \"click\"\ndescription = \"Test custom grid layout.\"\n\n[defaults]\ngap_scale = 1.5\n",
    )
    .expect("write manifest.toml");
    fs::write(
        custom_dir.join("layout.luau"),
        "local M = {}\nfunction M.compute(ctx)\n    return {}\nend\nreturn M\n",
    )
    .expect("write layout.luau");
}

#[test]
fn layout_reload_discovers_newly_created_user_layout_and_returns_metadata() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let layouts_dir = tmp.path().join("layouts");
    assert!(!layouts_dir.exists());

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-layout-reload-test".to_owned(),
        Size::new(1280, 720),
        false,
        Some(&layouts_dir),
        None,
        None,
    )
    .expect("init KylverState");
    state.workspace_layouts_path = Some(tmp.path().join("layouts.toml"));

    write_custom_layout(&layouts_dir);

    let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) =
        handle_request(&mut state, ControlRequest::LayoutReload)
    else {
        panic!("expected immediate Ok response for LayoutReload");
    };
    assert!(
        message
            .as_deref()
            .unwrap_or_default()
            .contains("Layouts reloaded"),
        "unexpected message: {message:?}"
    );
    let payload = data.expect("LayoutReload must return payload");
    let layouts: Vec<String> =
        serde_json::from_value(payload["layouts"].clone()).expect("layouts array");
    assert!(layouts.contains(&"user.test-grid".to_owned()));
    assert!(
        state
            .core
            .available_layouts()
            .contains(&"user.test-grid".to_owned())
    );

    let custom = payload["entries"]
        .as_array()
        .expect("entries array")
        .iter()
        .find(|entry| entry["id"] == "user.test-grid")
        .expect("custom layout entry metadata");
    assert_eq!(custom["name"], "Test Grid");
    assert_eq!(custom["version"], "0.2.0");
    assert_eq!(custom["icon"], "layout-grid");
    assert_eq!(custom["focus_policy"], "click");
    assert_eq!(custom["description"], "Test custom grid layout.");
    assert_eq!(custom["is_user_dir"], true);
    assert_eq!(custom["defaults"]["gap_scale"], json!(1.5));
    let dir = custom["dir"].as_str().expect("layout dir string");
    assert_eq!(
        Path::new(dir),
        layouts_dir.join("test-grid"),
        "expected plugin dir in entry metadata"
    );
}

fn init_layout_ipc_state(
    display: &Display<KylverState>,
    socket_name: &str,
    layouts_dir: &Path,
    layouts_toml: &Path,
) -> KylverState {
    let mut state = KylverState::new(
        display.handle(),
        socket_name.to_owned(),
        Size::new(1280, 720),
        false,
        Some(layouts_dir),
        None,
        None,
    )
    .expect("init KylverState");
    state.workspace_layouts_path = Some(layouts_toml.to_path_buf());
    state
}

#[test]
fn disabled_layout_disappears_from_switching_but_keeps_active_workspace_and_entry() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let layouts_toml = tmp.path().join("layouts.toml");
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = init_layout_ipc_state(
        &display,
        "kylver-ipc-layout-disable-test",
        &tmp.path().join("layouts"),
        &layouts_toml,
    );

    let set_scroll = ControlRequest::LayoutSet {
        id: "kylver.scroll".to_owned(),
        output: None,
    };
    assert!(matches!(
        handle_request(&mut state, set_scroll.clone()),
        DispatchOutcome::Immediate(ControlResponse::Ok { .. })
    ));
    assert_eq!(state.core.active_layout_id(), "kylver.scroll");

    let mut cfg = kylver_luau::WorkspaceLayoutConfig::load_from_path(&layouts_toml)
        .expect("load layouts.toml");
    cfg.set_enabled("kylver.scroll", false);
    cfg.save_atomic(&layouts_toml).expect("save layouts.toml");
    state.reload_workspace_layouts();
    assert_eq!(state.core.active_layout_id(), "kylver.scroll");
    assert!(
        !state
            .compositor_snapshot()
            .available_layouts
            .contains(&"kylver.scroll".to_owned())
    );

    let DispatchOutcome::Immediate(ControlResponse::Ok { data, .. }) =
        handle_request(&mut state, ControlRequest::LayoutReload)
    else {
        panic!("expected LayoutReload ok");
    };
    let payload = data.expect("payload");
    let layouts: Vec<String> =
        serde_json::from_value(payload["layouts"].clone()).expect("layouts array");
    assert!(!layouts.contains(&"kylver.scroll".to_owned()));
    let scroll_entry = payload["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["id"] == "kylver.scroll")
        .expect("disabled layout must remain in entries");
    assert_eq!(scroll_entry["enabled"], false);
    assert_eq!(state.core.active_layout_id(), "kylver.scroll");

    assert!(matches!(
        handle_request(&mut state, ControlRequest::LayoutCycle { output: None }),
        DispatchOutcome::Immediate(ControlResponse::Ok { .. })
    ));
    assert_ne!(state.core.active_layout_id(), "kylver.scroll");

    let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
        handle_request(&mut state, set_scroll)
    else {
        panic!("expected setting disabled layout to fail");
    };
    assert!(message.contains("disabled"), "unexpected error: {message}");
}

#[test]
fn layout_reload_syncs_disabled_state_from_layouts_toml() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let layouts_toml = tmp.path().join("layouts.toml");
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = init_layout_ipc_state(
        &display,
        "kylver-ipc-layout-reload-sync-test",
        &tmp.path().join("layouts"),
        &layouts_toml,
    );

    let mut cfg = kylver_luau::WorkspaceLayoutConfig::load_from_path(&layouts_toml)
        .expect("load layouts.toml");
    cfg.set_enabled("kylver.scroll", false);
    cfg.save_atomic(&layouts_toml).expect("save disabled");

    let DispatchOutcome::Immediate(ControlResponse::Ok { data, .. }) =
        handle_request(&mut state, ControlRequest::LayoutReload)
    else {
        panic!("expected LayoutReload ok on disable");
    };
    let payload = data.expect("disable payload");
    let layouts: Vec<String> =
        serde_json::from_value(payload["layouts"].clone()).expect("layouts array");
    assert!(!layouts.contains(&"kylver.scroll".to_owned()));
    let entry = payload["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|e| e["id"] == "kylver.scroll")
        .expect("scroll entry");
    assert_eq!(entry["enabled"], false);
    assert!(state.core.is_layout_disabled("kylver.scroll"));

    cfg.set_enabled("kylver.scroll", true);
    cfg.save_atomic(&layouts_toml).expect("save re-enabled");

    let DispatchOutcome::Immediate(ControlResponse::Ok { data, .. }) =
        handle_request(&mut state, ControlRequest::LayoutReload)
    else {
        panic!("expected LayoutReload ok on re-enable");
    };
    let payload = data.expect("re-enable payload");
    let layouts: Vec<String> =
        serde_json::from_value(payload["layouts"].clone()).expect("layouts array");
    assert!(layouts.contains(&"kylver.scroll".to_owned()));
    let entry = payload["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|e| e["id"] == "kylver.scroll")
        .expect("scroll entry");
    assert_eq!(entry["enabled"], true);
    assert!(!state.core.is_layout_disabled("kylver.scroll"));
}
