// SPDX-License-Identifier: MIT

use kylver_services::launcher::PinEntry;

use super::customize::new_menu;
use super::*;

fn assert_foot_label(menu: &mut MenuPanel, expected: &str, pinned: bool) {
    menu.update(|state| {
        assert_eq!(
            state
                .launcher
                .menu_tree
                .get("apps.foot")
                .map(|item| item.label.as_str()),
            Some(expected)
        );
        assert_eq!(
            state
                .pinned_tiles
                .iter()
                .find(|tile| tile.item_id == "apps.foot")
                .map(|tile| tile.label.as_str()),
            pinned.then_some(expected)
        );
        state.open_all_apps(None);
        assert_eq!(
            state
                .browse_rows
                .iter()
                .find(|row| row.item_id == "apps.foot")
                .map(|row| row.label.as_str()),
            Some(expected)
        );
        state.set_query(expected);
        assert_eq!(
            state
                .search_rows
                .iter()
                .find(|entry| entry.row.item_id == "apps.foot")
                .map(|entry| entry.row.label.as_str()),
            Some(expected)
        );
        if !pinned {
            state.set_query("Legacy Shell");
            assert!(
                state
                    .search_rows
                    .iter()
                    .all(|entry| entry.row.item_id != "apps.foot"),
                "unpinned app must stop matching its removed legacy pin label"
            );
        }
        state.set_query("");
        state.return_home(None);
    });
}

#[test]
fn unpin_undo_ack_and_rollback_keep_legacy_pin_label_in_sync() {
    let mut menu = new_menu();
    assert_foot_label(&mut menu, "Legacy Shell", true);

    menu.update(|state| {
        assert!(state.unpin_item_with_feedback("apps.foot", "Legacy Shell"));
    });
    assert_foot_label(&mut menu, "Foot Terminal", false);
    assert_eq!(
        menu.command("pin-result", r#"{"ok":true,"seq":1}"#)["ok"],
        true
    );

    let legacy_pins = serde_json::json!({
        "ok": true,
        "op": "pin",
        "pins": [PinEntry::Item {
            id: "apps.foot".to_owned(),
            label: Some("Legacy Shell".to_owned()),
        }],
    })
    .to_string();
    assert_eq!(menu.command("pin-result", &legacy_pins)["ok"], true);
    assert_foot_label(&mut menu, "Legacy Shell", true);

    menu.update(|state| {
        assert!(state.unpin_item_with_feedback("apps.foot", "Legacy Shell"));
    });
    assert_eq!(
        menu.command("pin-result", r#"{"ok":true,"seq":2}"#)["ok"],
        true
    );
    menu.update(|state| {
        assert!(state.undo_last_unpin(None));
    });
    assert_foot_label(&mut menu, "Legacy Shell", true);

    menu.update(|state| {
        state.rollback_failed_pin_save("disk full");
    });
    assert_foot_label(&mut menu, "Foot Terminal", false);
}
