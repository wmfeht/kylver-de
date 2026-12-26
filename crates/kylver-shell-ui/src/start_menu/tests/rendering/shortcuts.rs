// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::ipc::KeybindSummary;

struct PinHintCase {
    pin_count: usize,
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
    keybinds: Vec<KeybindSummary>,
) -> ShellSnapshot {
    let hub = ServiceHub::offline();
    hub.set_launcher_snapshot(ten_pin_launcher(pin_count));
    hub.update_keybinds(keybinds);
    let mut snap = hub.snapshot();
    snap.config.launcher = LauncherConfig::default();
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

fn assert_pin_count_hints(case: &PinHintCase) {
    let snap = snapshot_with_pins_and_binding(case.pin_count, vec![launcher_keybind("Mod+D")]);
    let menu = MenuPanel::visible(StartMenuState::from_snapshot(&snap));
    let els = elements(&menu);
    let all_text: String = els
        .iter()
        .filter_map(|el| el.text.as_deref())
        .collect::<Vec<_>>()
        .join("\n");
    let a11y_json = menu.panel.cpu_runtime().runtime().a11y_json();

    assert_eq!(
        element_text(&els, "startmenu-pinned-meta"),
        None,
        "pin_count={} must omit redundant PINNED count meta",
        case.pin_count
    );
    assert_eq!(
        element_text(&els, "startmenu-result-count"),
        None,
        "pin_count={} must omit redundant footer item count badge",
        case.pin_count
    );
    assert_eq!(
        element_text(&els, "startmenu-footer-hint").as_deref(),
        Some(case.expected_footer),
        "pin_count={}",
        case.pin_count
    );
    assert!(
        els.iter()
            .any(|el| el.key.as_deref() == Some(ALL_APPS_BUTTON_KEY)),
        "pin_count={} must render All apps button in header",
        case.pin_count
    );
    for text in [&all_text, &a11y_json] {
        assert!(
            !text.contains("Alt 1-9") && !text.contains("Alt 1–9"),
            "pin_count={} must never advertise Alt for pins",
            case.pin_count
        );
        assert!(
            !text.contains("Super Space"),
            "pin_count={} must not show hardcoded Super Space",
            case.pin_count
        );
        if case.pin_count == 0 {
            assert!(
                !text.contains("Ctrl+1"),
                "empty pins must hide Ctrl+1–9 legend"
            );
        }
    }

    assert_tile_badges(&menu, &els);
}

fn assert_tile_badges(menu: &MenuPanel, els: &[rune::ElementInfo]) {
    const SLOTS: [&str; 10] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];
    for (idx, tile) in menu.state().pinned_tiles.iter().enumerate() {
        let key = pinned_tile_key(&tile.item_id);
        let tile_texts = texts_inside(els, &key).expect("pinned tile rendered");
        let &digit = SLOTS.get(idx).expect("shelf holds at most 10 slots");
        let expected = format!("Ctrl+{digit}");
        assert_eq!(tile.shortcut, Some(digit));
        assert!(
            tile_texts.iter().any(|t| t == &expected),
            "tile {idx} texts {tile_texts:?} must contain {expected}"
        );
    }
}

#[test]
fn pin_shortcut_hints_match_occupied_slots_for_list_and_tiles() {
    let cases = [
        PinHintCase {
            pin_count: 0,
            expected_footer: "←↑↓→ Navigate · Esc Close",
        },
        PinHintCase {
            pin_count: 1,
            expected_footer: "←↑↓→ Navigate · ↵ Launch App 1 · Alt+Arrows Move · Ctrl+1 Pin · Esc Close",
        },
        PinHintCase {
            pin_count: 6,
            expected_footer: "←↑↓→ Navigate · ↵ Launch App 1 · Alt+Arrows Move · Ctrl+1–6 Pins · Esc Close",
        },
        PinHintCase {
            pin_count: 10,
            expected_footer: "←↑↓→ Navigate · ↵ Launch App 1 · Alt+Arrows Move · Ctrl+1–0 Pins · Esc Close",
        },
    ];
    for case in &cases {
        assert_pin_count_hints(case);
    }
}

#[test]
fn launcher_shortcut_hint_tracks_live_keybinds_snapshot() {
    let hub = ServiceHub::offline();
    hub.set_launcher_snapshot(ten_pin_launcher(2));
    let mut menu = MenuPanel::visible(StartMenuState::from_snapshot(&hub.snapshot()));
    menu.panel.on_context(&context(hub.snapshot(), true));
    menu.frame(0.0);
    assert_eq!(menu.state().launcher_shortcut.as_deref(), Some("Mod+Space"));

    hub.update_keybinds(vec![launcher_keybind("Mod+D")]);
    menu.panel.on_context(&context(hub.snapshot(), true));
    menu.frame(0.0);
    assert_eq!(menu.state().launcher_shortcut.as_deref(), Some("Mod+D"));

    hub.update_keybinds(vec![launcher_keybind("Ctrl+Shift+Space")]);
    menu.panel.on_context(&context(hub.snapshot(), true));
    menu.frame(0.0);
    assert_eq!(
        menu.state().launcher_shortcut.as_deref(),
        Some("Ctrl+Shift+Space")
    );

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
    assert_eq!(menu.state().launcher_shortcut, None);
}

#[test]
fn ctrl_1_through_0_activate_occupied_pins_and_alt_is_ignored() {
    let snap = snapshot_with_pins_and_binding(10, vec![launcher_keybind("Mod+D")]);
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

    for slot in 1..=10u8 {
        let digit = kylver_services::pin_slot_digit(slot)
            .expect("digit")
            .to_string();
        menu.shortcut(&digit, alt);
        assert!(
            menu.actions().is_empty(),
            "Alt+{digit} must not activate pinned slot"
        );
    }

    for slot in 1..=10u8 {
        let digit = kylver_services::pin_slot_digit(slot)
            .expect("digit")
            .to_string();
        menu.show();
        menu.shortcut(&digit, ctrl);
        assert_eq!(
            menu.actions(),
            vec![
                ShellAction::LaunchApp {
                    program: format!("app-{slot}"),
                    args: Vec::new(),
                    terminal: false,
                    desktop_id: Some(format!("app-{slot}")),
                },
                ShellAction::HideLauncher,
            ],
            "Ctrl+{digit} must launch pinned slot {slot}"
        );
    }

    // With a single pin, Ctrl+1 activates it and Ctrl+2..9 are safe no-ops.
    let single = snapshot_with_pins_and_binding(1, vec![launcher_keybind("Mod+D")]);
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
                desktop_id: Some("app-1".to_owned()),
            },
            ShellAction::HideLauncher,
        ]
    );
}
