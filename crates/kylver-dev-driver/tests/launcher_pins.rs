// SPDX-License-Identifier: MIT

use std::fs;
use std::path::Path;
use std::sync::Arc;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{
    LauncherSnapshot, PinEntry, PinStore, PinnedChild, ServiceHub, ServicePaths,
};
use kylver_settings::pages::launcher::{pin_move_down_key, pin_move_up_key};
use kylver_settings::{
    KylverSettingsHost, LiveSettingsHost, SETTINGS_WIDTH, SettingsPage, SettingsState, view,
};
use kylver_shell_core::{
    CpuPanelRuntime, PanelDriver, ShellAction, ShellDispatcher, SurfaceContext,
};
use kylver_shell_ui::start_menu::{START_MENU_ID, StartMenu, StartMenuState};
use rune::{Key, KeyEvent, Mods, PointerButton};

type SettingsPanel = CpuPanelRuntime<SettingsState>;

fn write_desktop_app(app_dir: &Path, desktop_id: &str, name: &str, exec: &str) {
    fs::create_dir_all(app_dir).expect("create app dir");
    fs::write(
        app_dir.join(format!("{desktop_id}.desktop")),
        format!("[Desktop Entry]\nType=Application\nName={name}\nExec={exec}\n"),
    )
    .expect("write desktop entry");
}

fn seed_standard_apps(paths: &ServicePaths) {
    let app_dir = &paths.app_dirs[0];
    write_desktop_app(app_dir, "foot", "Foot Terminal", "foot");
    write_desktop_app(app_dir, "firefox", "Firefox", "firefox");
    write_desktop_app(app_dir, "neovim", "Neovim", "nvim");
    for n in 4..=10 {
        write_desktop_app(
            app_dir,
            &format!("app-{n}"),
            &format!("App {n}"),
            &format!("app-{n}"),
        );
    }
}

fn open_settings(paths: &ServicePaths, root: &Path) -> SettingsPanel {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(LiveSettingsHost::with_service_paths(
        paths.clone(),
        None,
        root.join("missing.sock"),
        None,
    ));
    let state = SettingsState::new(host, SettingsPage::Launcher);
    let mut rt = CpuPanelRuntime::new(
        "kylver.settings",
        state,
        view,
        (SETTINGS_WIDTH, 2200.0),
        1.0,
    )
    .expect("create settings runtime");
    step_settings(&mut rt);
    rt
}

fn step_settings(rt: &mut SettingsPanel) {
    rt.runtime_mut().settle_all();
    let commit = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("step settings")
        .expect("settings commit");
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
}

fn set_search(rt: &mut SettingsPanel, query: &str) {
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text(query.to_owned());
        true
    });
    step_settings(rt);
}

fn reload_settings(rt: &mut SettingsPanel) {
    let _ = rt.update_state(|s, _| {
        s.refresh_from_host();
        true
    });
    step_settings(rt);
}

fn click_settings_key(rt: &mut SettingsPanel, key: &str) {
    step_settings(rt);
    let (x, y) = rt
        .runtime()
        .find(key)
        .unwrap_or_else(|| panic!("missing {key}"));
    rt.pointer_move(x, y);
    rt.pointer_button(x, y, PointerButton::Primary, true);
    rt.pointer_button(x, y, PointerButton::Primary, false);
    step_settings(rt);
}

fn row_texts(rt: &SettingsPanel, item_id: &str) -> Vec<String> {
    let key = format!("launcher-pin-{item_id}");
    let rect = rt
        .runtime()
        .presented(&key)
        .unwrap_or_else(|| panic!("missing row {key}"))
        .0;
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter(|el| {
            let [x, y, w, h] = el.rect;
            let (cx, cy) = (x + w * 0.5, y + h * 0.5);
            cx >= rect[0] && cx <= rect[0] + rect[2] && cy >= rect[1] && cy <= rect[1] + rect[3]
        })
        .filter_map(|el| el.text)
        .collect()
}

fn row_ctrl_badge(rt: &SettingsPanel, item_id: &str) -> Option<String> {
    row_texts(rt, item_id)
        .into_iter()
        .find(|t| t.starts_with("Ctrl+"))
}

fn load_launcher_snapshot(paths: &ServicePaths) -> kylver_services::ShellSnapshot {
    let hub = ServiceHub::offline();
    let launcher = LauncherSnapshot::load_from(
        &paths.app_dirs,
        paths.pins.as_deref(),
        paths.recent_xbel.as_deref(),
        10,
        &[],
        None,
    );
    hub.set_launcher_snapshot(launcher);
    hub.snapshot()
}

fn capture_launcher_shortcut(paths: &ServicePaths, digit: char) -> Vec<ShellAction> {
    let snap = Arc::new(load_launcher_snapshot(paths));
    let mut panel = StartMenu::from_state(StartMenuState::from_snapshot(&snap))
        .into_rune_panel()
        .expect("create launcher panel");
    let (tx, rx) = std::sync::mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let ctx = SurfaceContext::new(START_MENU_ID, snap, None, (960.0, 600.0), 1.0, true);
    panel.set_viewport((960.0, 600.0), 1.0);
    panel.on_context(&ctx);
    panel.set_visible(true);
    let _ = panel.step_frame(0.0, &dispatcher);
    let ev = KeyEvent {
        key: Key::Text(digit.to_string()),
        mods: Mods {
            ctrl: true,
            cmd: true,
            ..Mods::default()
        },
    };
    panel.on_key(ev, true, false, &dispatcher);
    let _ = panel.step_frame(0.016, &dispatcher);
    rx.try_iter().collect()
}

fn program_for_id(id: &str) -> String {
    match id {
        "apps.foot" => "foot".to_owned(),
        "apps.firefox" => "firefox".to_owned(),
        "apps.neovim" => "nvim".to_owned(),
        other => other.strip_prefix("apps.").unwrap_or(other).to_owned(),
    }
}

fn assert_row_metadata(rt: &SettingsPanel, item: &kylver_settings::PinnedItemSummary) {
    let texts = row_texts(rt, &item.id);
    assert!(texts.iter().any(|t| t == &item.label), "{texts:?}");
    if let Some(folder) = &item.folder_name {
        assert!(texts.iter().any(|t| t == folder), "{texts:?}");
    }
    if !item.available {
        assert!(texts.iter().any(|t| t == "Unavailable"), "{texts:?}");
        assert_eq!(
            row_ctrl_badge(rt, &item.id),
            None,
            "unavailable {}",
            item.id
        );
    }
}

fn assert_shortcut_slot(
    rt: &SettingsPanel,
    paths: &ServicePaths,
    available: &[&kylver_settings::PinnedItemSummary],
    slot: usize,
) {
    let digit = char::from(b'0' + slot as u8);
    let actions = capture_launcher_shortcut(paths, digit);
    let Some(item) = available.get(slot - 1) else {
        assert!(
            actions.is_empty(),
            "unoccupied Ctrl+{digit} must not launch: {actions:?}"
        );
        return;
    };
    let expected_badge = format!("Ctrl+{slot}");
    assert_eq!(
        row_ctrl_badge(rt, &item.id).as_deref(),
        Some(expected_badge.as_str()),
        "slot {slot} item {}",
        item.id
    );
    assert_eq!(
        actions,
        vec![
            ShellAction::LaunchApp {
                program: program_for_id(&item.id),
                args: Vec::new(),
                terminal: false,
            },
            ShellAction::HideLauncher,
        ],
        "captured Ctrl+{digit} for {}",
        item.id
    );
}

fn assert_badges_match_captured_actions(rt: &mut SettingsPanel, paths: &ServicePaths) {
    let snap = load_launcher_snapshot(paths);
    let items = rt.inspect_state(|s| s.pinned_items.clone());
    let available: Vec<_> = items.iter().filter(|item| item.available).collect();
    assert_eq!(
        available.len(),
        snap.launcher
            .pins
            .resolve_entries(&snap.launcher.menu_tree)
            .iter()
            .filter(|pin| pin.available)
            .count()
    );
    for item in &items {
        assert_row_metadata(rt, item);
    }
    for slot in 1..=9usize {
        assert_shortcut_slot(rt, paths, &available, slot);
    }
    for item in available.iter().skip(9) {
        assert_eq!(
            row_ctrl_badge(rt, &item.id),
            None,
            "beyond slot 9 item {} must omit badge",
            item.id
        );
    }
}

fn seed_cross_surface_pins(pins_path: &Path) {
    let mut entries = vec![
        PinEntry::Item {
            id: "apps.foot".to_owned(),
            label: None,
        },
        PinEntry::Item {
            id: "apps.firefox".to_owned(),
            label: None,
        },
        PinEntry::Item {
            id: "apps.neovim".to_owned(),
            label: Some("Code Editor".to_owned()),
        },
        PinEntry::Item {
            id: "apps.missing-tool".to_owned(),
            label: None,
        },
        PinEntry::Folder {
            id: "folder.work".to_owned(),
            name: "Work".to_owned(),
            expanded: true,
            items: vec![
                PinnedChild {
                    id: "apps.app-4".to_owned(),
                    label: Some("Fourth".to_owned()),
                },
                PinnedChild {
                    id: "apps.app-5".to_owned(),
                    label: None,
                },
            ],
        },
    ];
    entries.extend((6..=10).map(|n| PinEntry::Item {
        id: format!("apps.app-{n}"),
        label: None,
    }));
    PinStore::from_entries(entries)
        .save(pins_path)
        .expect("save pins.toml");
}

#[test]
fn settings_badges_match_captured_launcher_shortcuts_across_filter_reorder_reload_and_remove() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    seed_standard_apps(&paths);
    let pins_path = paths.pins.clone().expect("pins path");
    seed_cross_surface_pins(&pins_path);

    let mut rt = open_settings(&paths, tmp.path());
    assert_badges_match_captured_actions(&mut rt, &paths);

    set_search(&mut rt, "firefox");
    assert_eq!(
        row_ctrl_badge(&rt, "apps.firefox").as_deref(),
        Some("Ctrl+2")
    );
    set_search(&mut rt, "app-10");
    assert_eq!(row_ctrl_badge(&rt, "apps.app-10"), None);
    set_search(&mut rt, "unavailable");
    assert!(
        row_texts(&rt, "apps.missing-tool")
            .iter()
            .any(|t| t == "Unavailable")
    );
    assert_eq!(row_ctrl_badge(&rt, "apps.missing-tool"), None);
    set_search(&mut rt, "");

    click_settings_key(&mut rt, &pin_move_down_key("apps.app-9"));
    assert_eq!(
        rt.inspect_state(|s| s.status_banner.clone()),
        Some("Moved App 9 to slot 11 of 11".to_owned())
    );
    assert_eq!(row_ctrl_badge(&rt, "apps.app-9"), None);
    assert_eq!(
        row_ctrl_badge(&rt, "apps.app-10").as_deref(),
        Some("Ctrl+9")
    );
    assert_badges_match_captured_actions(&mut rt, &paths);

    click_settings_key(&mut rt, &pin_move_up_key("apps.app-9"));
    assert_eq!(
        rt.inspect_state(|s| s.status_banner.clone()),
        Some("Moved App 9 to slot 10 of 11 (Ctrl+9)".to_owned())
    );
    assert_badges_match_captured_actions(&mut rt, &paths);

    let mut disk = PinStore::load(&pins_path).expect("load pins");
    assert!(disk.move_up("apps.missing-tool"));
    assert!(disk.move_up("apps.missing-tool"));
    assert!(disk.move_up("apps.missing-tool"));
    disk.save(&pins_path).expect("save reordered pins");
    reload_settings(&mut rt);
    assert_eq!(row_ctrl_badge(&rt, "apps.missing-tool"), None);
    assert_eq!(row_ctrl_badge(&rt, "apps.foot").as_deref(), Some("Ctrl+1"));
    assert_eq!(
        row_ctrl_badge(&rt, "apps.firefox").as_deref(),
        Some("Ctrl+2")
    );
    assert_badges_match_captured_actions(&mut rt, &paths);

    set_search(&mut rt, "firefox");
    assert_eq!(
        row_ctrl_badge(&rt, "apps.firefox").as_deref(),
        Some("Ctrl+2")
    );
    set_search(&mut rt, "");

    click_settings_key(&mut rt, "launcher-unpin-apps.foot");
    assert_eq!(
        row_ctrl_badge(&rt, "apps.firefox").as_deref(),
        Some("Ctrl+1")
    );
    assert_badges_match_captured_actions(&mut rt, &paths);
}

#[test]
fn settings_and_launcher_agree_on_missing_and_empty_pins() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    seed_standard_apps(&paths);
    let pins_path = paths.pins.clone().expect("pins path");

    let mut rt = open_settings(&paths, tmp.path());
    assert!(!pins_path.exists());
    let missing_snap = load_launcher_snapshot(&paths);
    assert_eq!(
        rt.inspect_state(|s| s
            .pinned_items
            .iter()
            .map(|i| i.id.clone())
            .collect::<Vec<_>>()),
        missing_snap.launcher.pins.ids()
    );
    assert_eq!(row_ctrl_badge(&rt, "apps.foot").as_deref(), Some("Ctrl+1"));
    assert_eq!(
        row_ctrl_badge(&rt, "apps.firefox").as_deref(),
        Some("Ctrl+2")
    );
    assert_badges_match_captured_actions(&mut rt, &paths);

    click_settings_key(&mut rt, "launcher-unpin-apps.foot");
    assert!(pins_path.is_file());
    assert_eq!(
        row_ctrl_badge(&rt, "apps.firefox").as_deref(),
        Some("Ctrl+1")
    );
    assert_badges_match_captured_actions(&mut rt, &paths);

    fs::write(&pins_path, "").expect("write empty pins.toml");
    reload_settings(&mut rt);
    assert!(rt.inspect_state(|s| s.pinned_items.is_empty()));
    let empty_snap = load_launcher_snapshot(&paths);
    assert!(empty_snap.launcher.pins.entries().is_empty());
    assert!(capture_launcher_shortcut(&paths, '1').is_empty());
}

#[test]
fn unavailable_only_pins_stay_distinct_from_starter_pins_until_removed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    seed_standard_apps(&paths);
    let pins_path = paths.pins.clone().expect("pins path");

    PinStore::from_ids(["apps.ghost".to_owned()])
        .save(&pins_path)
        .expect("save unavailable-only");
    let mut rt = open_settings(&paths, tmp.path());
    let ghost_items = rt.inspect_state(|s| s.pinned_items.clone());
    assert_eq!(ghost_items.len(), 1);
    assert_eq!(ghost_items[0].id, "apps.ghost");
    assert!(!ghost_items[0].available);
    assert_eq!(row_ctrl_badge(&rt, "apps.ghost"), None);
    assert!(
        row_texts(&rt, "apps.ghost")
            .iter()
            .any(|t| t == "Unavailable")
    );
    let ghost_snap = load_launcher_snapshot(&paths);
    assert!(
        ghost_snap
            .launcher
            .pins
            .resolve_entries(&ghost_snap.launcher.menu_tree)
            .iter()
            .all(|p| !p.available)
    );
    assert!(capture_launcher_shortcut(&paths, '1').is_empty());

    click_settings_key(&mut rt, "launcher-unpin-apps.ghost");
    reload_settings(&mut rt);
    assert!(rt.inspect_state(|s| s.pinned_items.is_empty()));
    assert!(
        load_launcher_snapshot(&paths)
            .launcher
            .pins
            .entries()
            .is_empty()
    );
}
