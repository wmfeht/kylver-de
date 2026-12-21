// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::ipc::KeybindSummary;

struct PinHintCase {
    pin_count: usize,
    expected_meta: &'static str,
    expected_footer: &'static str,
}

fn launcher_keybind(chord: &str) -> KeybindSummary {
    KeybindSummary {
        id: "launcher_toggle".to_owned(),
        chord: chord.to_owned(),
        default_chord: "Mod+Space".to_owned(),
        label: "Toggle Launcher".to_owned(),
        description: "Open or close the application launcher.".to_owned(),
        category: "Shell & Apps".to_owned(),
        overridden: chord != "Mod+Space",
        layout: None,
    }
}

fn ten_pin_launcher(pin_count: usize) -> LauncherSnapshot {
    let apps: Vec<DesktopApp> = (1..=10)
        .map(|n| {
            sample_app(
                &format!("app-{n}"),
                &format!("App {n}"),
                &format!("app-{n}"),
                &["test"],
            )
        })
        .collect();
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let pins = PinStore::from_ids(apps.iter().take(pin_count).map(|app| app.id.clone()));
    LauncherSnapshot {
        apps,
        pins,
        menu_tree,
        ..LauncherSnapshot::default()
    }
}

fn snapshot_with_pins_and_binding(
    pin_count: usize,
    pinned_layout: PinnedLayout,
    keybinds: Vec<KeybindSummary>,
) -> ShellSnapshot {
    let hub = ServiceHub::offline();
    hub.set_launcher_snapshot(ten_pin_launcher(pin_count));
    hub.update_keybinds(keybinds);
    let mut snap = hub.snapshot();
    snap.config.launcher = LauncherConfig {
        layout: LauncherLayout::StartMenu,
        pinned_layout,
        ..LauncherConfig::default()
    };
    snap
}

fn elements(menu: &MenuPanel) -> Vec<rune::ElementInfo> {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .collect()
}

fn element_text(els: &[rune::ElementInfo], key: &str) -> Option<String> {
    els.iter()
        .find(|el| el.key.as_deref() == Some(key))
        .and_then(|el| el.text.clone())
}

fn texts_inside(els: &[rune::ElementInfo], key: &str) -> Option<Vec<String>> {
    let [x, y, w, h] = els.iter().find(|el| el.key.as_deref() == Some(key))?.rect;
    Some(
        els.iter()
            .filter(|el| {
                let [left, top, width, height] = el.rect;
                (x..x + w).contains(&(left + width * 0.5))
                    && (y..y + h).contains(&(top + height * 0.5))
            })
            .filter_map(|el| el.text.clone())
            .collect(),
    )
}

fn assert_pin_count_hints(pinned_layout: PinnedLayout, case: &PinHintCase) {
    let snap = snapshot_with_pins_and_binding(
        case.pin_count,
        pinned_layout,
        vec![launcher_keybind("Mod+D")],
    );
    let menu = MenuPanel::visible(StartMenuState::from_snapshot(&snap));
    let els = elements(&menu);
    let all_text: String = els
        .iter()
        .filter_map(|el| el.text.as_deref())
        .collect::<Vec<_>>()
        .join("\n");
    let a11y_json = menu.panel.cpu_runtime().runtime().a11y_json();

    assert_eq!(
        element_text(&els, "startmenu-pinned-meta").as_deref(),
        Some(case.expected_meta),
        "layout={pinned_layout:?} pin_count={}",
        case.pin_count
    );
    assert_eq!(
        element_text(&els, "startmenu-footer-hint").as_deref(),
        Some(case.expected_footer),
        "layout={pinned_layout:?} pin_count={}",
        case.pin_count
    );
    assert_eq!(
        texts_inside(&els, "startmenu-shortcut-hint"),
        Some(vec!["Mod+D".to_owned()]),
        "layout={pinned_layout:?} pin_count={} must retain rebound launcher key",
        case.pin_count
    );
    for text in [&all_text, &a11y_json] {
        assert!(
            !text.contains("Alt 1-9") && !text.contains("Alt 1–9"),
            "layout={pinned_layout:?} pin_count={} must never advertise Alt for pins",
            case.pin_count
        );
        assert!(
            !text.contains("Super Space"),
            "layout={pinned_layout:?} pin_count={} must not show hardcoded Super Space",
            case.pin_count
        );
        if case.pin_count == 0 {
            assert!(
                !text.contains("Ctrl+1"),
                "layout={pinned_layout:?} empty pins must hide Ctrl+1–9 legend"
            );
        }
    }

    assert_tile_badges(&menu, &els);
}

fn assert_tile_badges(menu: &MenuPanel, els: &[rune::ElementInfo]) {
    const SLOTS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];
    for (idx, tile) in menu.state().pinned_tiles.iter().enumerate() {
        let key = pinned_tile_key(&tile.item_id);
        let tile_texts = texts_inside(els, &key).expect("pinned tile rendered");
        if let Some(&digit) = SLOTS.get(idx) {
            let expected = format!("Ctrl+{digit}");
            assert_eq!(tile.shortcut, Some(digit));
            assert!(
                tile_texts.iter().any(|t| t == &expected),
                "tile {idx} texts {tile_texts:?} must contain {expected}"
            );
        } else {
            assert_eq!(
                tile.shortcut, None,
                "tile {idx} beyond slot 9 has no shortcut"
            );
            assert!(
                !tile_texts.iter().any(|t| t.contains("Ctrl+")),
                "tile {idx} beyond slot 9 must not advertise a Ctrl shortcut: {tile_texts:?}"
            );
        }
    }
}

#[test]
fn pin_shortcut_hints_match_occupied_slots_for_list_and_tiles() {
    let cases = [
        PinHintCase {
            pin_count: 0,
            expected_meta: "Optional",
            expected_footer: "↑↓ Navigate · ↵ Open · Esc Close",
        },
        PinHintCase {
            pin_count: 1,
            expected_meta: "1 · Ctrl+1",
            expected_footer: "↑↓ Navigate · ↵ Open · Ctrl+1 Pin · Esc Close",
        },
        PinHintCase {
            pin_count: 6,
            expected_meta: "6 · Ctrl+1–6",
            expected_footer: "↑↓ Navigate · ↵ Open · Ctrl+1–6 Pins · Esc Close",
        },
        PinHintCase {
            pin_count: 10,
            expected_meta: "10 · Ctrl+1–9",
            expected_footer: "↑↓ Navigate · ↵ Open · Ctrl+1–9 Pins · Esc Close",
        },
    ];
    for layout in [PinnedLayout::List, PinnedLayout::Tiles] {
        for case in &cases {
            assert_pin_count_hints(layout, case);
        }
    }
}

#[test]
fn launcher_shortcut_hint_tracks_live_keybinds_snapshot() {
    let hub = ServiceHub::offline();
    hub.set_launcher_snapshot(ten_pin_launcher(2));
    let mut menu = MenuPanel::visible(StartMenuState::from_snapshot(&hub.snapshot()));
    menu.panel.on_context(&context(hub.snapshot(), true));
    menu.frame(0.0);

    assert_eq!(
        texts_inside(&elements(&menu), "startmenu-shortcut-hint"),
        Some(vec!["Mod+Space".to_owned()])
    );

    hub.update_keybinds(vec![launcher_keybind("Mod+D")]);
    menu.panel.on_context(&context(hub.snapshot(), true));
    menu.frame(0.0);
    assert_eq!(
        texts_inside(&elements(&menu), "startmenu-shortcut-hint"),
        Some(vec!["Mod+D".to_owned()])
    );

    hub.update_keybinds(vec![launcher_keybind("Ctrl+Shift+Space")]);
    menu.panel.on_context(&context(hub.snapshot(), true));
    menu.frame(0.0);
    assert_eq!(
        texts_inside(&elements(&menu), "startmenu-shortcut-hint"),
        Some(vec!["Ctrl+Shift+Space".to_owned()])
    );

    // Non-empty snapshot omitting launcher_toggle hides the hint instead of falling back.
    hub.update_keybinds(vec![KeybindSummary {
        id: "terminal_open".to_owned(),
        chord: "Mod+Return".to_owned(),
        default_chord: "Mod+Return".to_owned(),
        label: "Open Terminal".to_owned(),
        description: "Launch terminal.".to_owned(),
        category: "Shell & Apps".to_owned(),
        overridden: false,
        layout: None,
    }]);
    menu.panel.on_context(&context(hub.snapshot(), true));
    menu.frame(0.0);
    assert_eq!(
        texts_inside(&elements(&menu), "startmenu-shortcut-hint"),
        None
    );
}

#[test]
fn ctrl_1_through_9_activate_occupied_pins_and_alt_is_ignored() {
    let snap =
        snapshot_with_pins_and_binding(10, PinnedLayout::List, vec![launcher_keybind("Mod+D")]);
    let mut menu = MenuPanel::visible(StartMenuState::from_snapshot(&snap));
    menu.panel.on_keyboard_enter();

    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    let ctrl = Mods {
        ctrl: true,
        cmd: true,
        ..Mods::default()
    };

    for slot in 1..=9 {
        let digit = slot.to_string();
        menu.shortcut(&digit, alt);
        assert!(
            menu.actions().is_empty(),
            "Alt+{digit} must not activate pinned slot"
        );
    }

    for slot in 1..=9 {
        let digit = slot.to_string();
        menu.show();
        menu.shortcut(&digit, ctrl);
        assert_eq!(
            menu.actions(),
            vec![
                ShellAction::LaunchApp {
                    program: format!("app-{slot}"),
                    args: Vec::new(),
                    terminal: false,
                },
                ShellAction::HideLauncher,
            ],
            "Ctrl+{digit} must launch pinned slot {slot}"
        );
    }

    // With a single pin, Ctrl+1 activates it and Ctrl+2..9 are safe no-ops.
    let single =
        snapshot_with_pins_and_binding(1, PinnedLayout::List, vec![launcher_keybind("Mod+D")]);
    let mut single_menu = MenuPanel::visible(StartMenuState::from_snapshot(&single));
    single_menu.panel.on_keyboard_enter();
    for slot in 2..=9 {
        single_menu.shortcut(&slot.to_string(), ctrl);
        assert!(
            single_menu.actions().is_empty(),
            "unoccupied Ctrl+{slot} must be a no-op"
        );
    }
    single_menu.shortcut("1", ctrl);
    assert_eq!(
        single_menu.actions(),
        vec![
            ShellAction::LaunchApp {
                program: "app-1".to_owned(),
                args: Vec::new(),
                terminal: false,
            },
            ShellAction::HideLauncher,
        ]
    );
}
