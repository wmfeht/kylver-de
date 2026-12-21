// SPDX-License-Identifier: MIT

use super::*;

fn write_keybind_extension(ext_root: &TempDir) {
    let ext_dir = ext_root.path().join("test.kb");
    std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.kb"
name = "Keybinds Test"
version = "0.1.0"
kinds = ["service"]
capabilities = ["compositor", "ipc"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.init() return {} end
function M.on_ipc(_state, action, _args)
    if action == "keybinds" then
        return shell.compositor.keybinds()
    end
    return nil
end
return M
"#,
    )
    .expect("script");
}

fn check_launcher_chord(launcher: &Value) {
    assert_eq!(launcher["chord"], json!("Mod+D"));
    assert_eq!(launcher["default_chord"], json!("Mod+Space"));
}

fn check_cheatsheet_chord(cheatsheet: &Value) {
    assert_eq!(cheatsheet["chord"], json!("Mod+F1"));
    assert_eq!(cheatsheet["default_chord"], json!("Mod+Slash"));
}

#[test]
fn compositor_keybinds_merges_builtin_catalog_with_keybind_overrides() {
    use std::collections::BTreeMap;

    let tmp = TempDir::new().expect("tempdir");
    let kb_path = tmp.path().join("keybinds.toml");
    let overrides = KeybindOverrides {
        bindings: BTreeMap::from([
            ("launcher_toggle".to_owned(), "Mod+D".to_owned()),
            ("keybinds_cheatsheet".to_owned(), "Mod+F1".to_owned()),
            ("window_close".to_owned(), "Mod+W".to_owned()),
        ]),
        ..KeybindOverrides::default()
    };
    overrides.save_atomic(&kb_path).expect("save keybinds.toml");

    let hub = ServiceHub::offline();
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), ShellDispatcher::noop(), popups)
            .with_offline_io_sandbox(true)
            .with_keybinds_path(kb_path),
    );

    let ext_root = TempDir::new().expect("tempdir ext");
    write_keybind_extension(&ext_root);

    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(ext_root.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let result = mgr
        .on_ipc("test.kb", "keybinds", Vec::new())
        .expect("shell.compositor.keybinds()");
    let list = result.as_array().expect("keybinds must be array");
    assert_eq!(list.len(), BUILTIN_KEYBINDS.len());

    let launcher = list
        .iter()
        .find(|row| row["id"] == json!("launcher_toggle"))
        .expect("launcher_toggle entry");
    check_launcher_chord(launcher);

    assert_eq!(launcher["category"], json!("Shell & Apps"));
    assert_eq!(launcher["overridden"], json!(true));

    let cheatsheet = list
        .iter()
        .find(|row| row["id"] == json!("keybinds_cheatsheet"))
        .expect("keybinds_cheatsheet entry");
    check_cheatsheet_chord(cheatsheet);

    assert_eq!(cheatsheet["category"], json!("System & Overlays"));
    assert_eq!(cheatsheet["overridden"], json!(true));

    let vol_up = list
        .iter()
        .find(|row| row["id"] == json!("audio_volume_up"))
        .expect("audio_volume_up entry");
    assert_eq!(vol_up["chord"], vol_up["default_chord"]);
    assert_eq!(vol_up["category"], json!("Hardware & Media"));
    assert_eq!(vol_up["overridden"], json!(false));

    let window_close = list
        .iter()
        .find(|row| row["id"] == json!("window_close"))
        .expect("window_close entry");
    assert_eq!(window_close["chord"], json!("Mod+W"));
    assert_eq!(window_close["default_chord"], json!("Mod+W"));
    assert_eq!(window_close["overridden"], json!(true));

    hub.stop();
}

#[test]
fn compositor_keybinds_prefers_live_snapshot_bindings() {
    use kylver_protocol::ipc::KeybindSummary;

    let hub = ServiceHub::offline();
    hub.update_keybinds(vec![
        KeybindSummary {
            id: "keybinds_cheatsheet".to_owned(),
            chord: "Mod+Slash".to_owned(),
            default_chord: "Mod+Slash".to_owned(),
            label: "Keybindings Cheatsheet".to_owned(),
            description: "Open help dialog".to_owned(),
            category: "System & Overlays".to_owned(),
            overridden: false,
            layout: None,
        },
        KeybindSummary {
            id: "scroll.center_column".to_owned(),
            chord: "Mod+C".to_owned(),
            default_chord: "Mod+C".to_owned(),
            label: "Center Column".to_owned(),
            description: "Center the focused column.".to_owned(),
            category: "Windows & Layout".to_owned(),
            overridden: false,
            layout: Some("kylver.scroll".to_owned()),
        },
    ]);

    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), ShellDispatcher::noop(), popups)
            .with_offline_io_sandbox(true),
    );
    let ext_root = TempDir::new().expect("tempdir ext");
    write_keybind_extension(&ext_root);

    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(ext_root.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let result = mgr
        .on_ipc("test.kb", "keybinds", Vec::new())
        .expect("shell.compositor.keybinds()");
    let list = result.as_array().expect("keybinds must be array");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["id"], json!("keybinds_cheatsheet"));
    assert_eq!(list[1]["layout"], json!("kylver.scroll"));

    hub.stop();
}
