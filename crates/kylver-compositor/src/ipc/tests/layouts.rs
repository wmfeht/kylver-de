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
