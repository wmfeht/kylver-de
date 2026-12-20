// SPDX-License-Identifier: MIT

use super::*;

fn themes_with_active_custom() -> Vec<Value> {
    let mut themes = default_themes();
    // Add an active custom user theme (even if backend marked deletable=true, must refuse!)
    themes.push(json!({
        "slug": "active-custom",
        "name": "Active Custom",
        "dir": "/home/tester/.config/kylver/themes/active-custom",
        "is_user": true,
        "is_stock": false,
        "deletable": true,
        "is_active": true,
        "is_light": false,
        "preview_path": null,
        "preview_file_size": null,
        "thumbnail_path": null,
        "background_count": 0,
        "palette": sample_palette("#1c1c28", "#2b2b3d", "#9ece6a")
    }));
    // Make tokyo-night inactive so active-custom is the active theme
    if let Some(obj) = themes[0].as_object_mut() {
        obj.insert("is_active".to_owned(), Value::Bool(false));
    }
    themes
}

#[test]
fn delete_confirm_flow_for_user_themes_and_refusal_for_stock_and_active_themes() {
    let bridge = Arc::new(ThemeMockBridge::new(themes_with_active_custom()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);

    // 1. Selected is active-custom (active user theme) -> Delete MUST be refused!
    assert_selected(&mut mgr, "active-custom");
    press(&mut mgr, "Delete");
    assert!(ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null());
    assert!(
        find_node_by_key(&render_theme_modal(&mut mgr, &ctx), "theme-delete-confirm").is_none()
    );

    // 2. Navigate to stock theme tokyo-night -> Delete MUST be refused!
    press(&mut mgr, "Home");
    assert_selected(&mut mgr, "tokyo-night");
    press(&mut mgr, "Delete");
    assert!(ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null());

    // 3. Navigate to deletable inactive user theme cafe-nord (index 4)
    navigate_to_cafe_nord(&mut mgr);
    open_delete_confirm(&mut mgr, "cafe-nord");
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["confirm_choice"],
        json!("cancel")
    );

    // Confirm overlay renders 340px panel and respects reduce_motion
    let confirm_tree = render_theme_modal(&mut mgr, &ctx);
    match find_node_by_key(&confirm_tree, "theme-delete-confirm") {
        Some(ViewNode::Col { props, .. }) => {
            assert_eq!(props.style.width, Some(340.0));
            assert!(props.style.transition.is_some());
        }
        other => panic!("expected theme-delete-confirm Col, got {other:?}"),
    }
    let reduced_ctx = ModalCtx {
        reduce_motion: true,
        ..ctx.clone()
    };
    let reduced_tree = render_theme_modal(&mut mgr, &reduced_ctx);
    match find_node_by_key(&reduced_tree, "theme-delete-confirm") {
        Some(ViewNode::Col { props, .. }) => {
            assert!(props.style.transition.is_none());
        }
        other => panic!("expected theme-delete-confirm Col under reduce_motion, got {other:?}"),
    }

    // Pressing Enter while on default "cancel" closes overlay without calling remove
    press(&mut mgr, "Enter");
    assert!(ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null());
    assert!(bridge.theme_calls("remove").is_empty());

    // Re-open confirm, press Right/Tab to focus "Delete", press Enter -> calls remove("cafe-nord")
    press(&mut mgr, "Delete");
    press(&mut mgr, "Tab");
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["confirm_choice"],
        json!("delete")
    );
    press(&mut mgr, "Enter");

    assert_eq!(bridge.theme_calls("remove"), vec![json!("cafe-nord")]);
    assert!(ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null());
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["count"],
        json!(5),
        "removed theme must be dropped from catalog immediately"
    );
}

fn navigate_to_cafe_nord(mgr: &mut ExtensionManager) {
    for _ in 0..3 {
        press(mgr, "ArrowRight");
    }
    assert_selected(mgr, "cafe-nord");
}

fn open_delete_confirm(mgr: &mut ExtensionManager, slug: &str) {
    press(mgr, "Delete");
    assert_eq!(
        ipc_status(mgr, "theme-picker")["confirm_delete_slug"],
        json!(slug)
    );
}

fn themes_with_symlink() -> Vec<Value> {
    let mut themes = default_themes();
    // Add a non-deletable custom user theme (e.g., symlinked user theme) that must NEVER be deletable
    // even when live-previewed.
    themes.push(json!({
        "slug": "symlink-custom",
        "name": "Symlink Custom",
        "dir": "/home/tester/.config/kylver/themes/symlink-custom",
        "is_user": true,
        "is_stock": false,
        "deletable": false,
        "is_active": false,
        "is_light": false,
        "preview_path": null,
        "preview_file_size": null,
        "thumbnail_path": null,
        "background_count": 0,
        "palette": sample_palette("#181825", "#262638", "#f38ba8")
    }));

    themes
}

#[test]
fn delete_live_previewed_user_theme_under_real_theme_service_semantics_and_confirm_reconciliation()
{
    let themes = themes_with_symlink();
    let bridge = Arc::new(ThemeMockBridge::new(themes.clone()));
    bridge.set_real_preview_semantics(true);
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);

    // 1. Navigate to non-deletable user theme `symlink-custom` (index 6 via End)
    //    `preview_colors("symlink-custom")` runs + `"theme.changed"` reloads catalog.
    press(&mut mgr, "End");
    assert_selected(&mut mgr, "symlink-custom");
    let _ = mgr.deliver_event("theme.changed", json!({ "slug": "symlink-custom" }));
    press(&mut mgr, "Delete");
    assert!(
        ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null(),
        "non-deletable user theme must never open delete confirm even while previewed"
    );

    // 2. Navigate to deletable user theme `cafe-nord` (step left twice from index 6 -> 4)
    press(&mut mgr, "ArrowLeft");
    press(&mut mgr, "ArrowLeft");
    assert_selected(&mut mgr, "cafe-nord");
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(true)
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_slug"],
        json!("cafe-nord")
    );

    // Real ThemeService emits "theme.changed" when preview_colors("cafe-nord") runs,
    // causing theme.list() to return deletable=false for "cafe-nord" while previewed.
    let _ = mgr.deliver_event("theme.changed", json!({ "slug": "cafe-nord" }));

    // Pressing Delete MUST still open confirm for live-previewed deletable user theme!
    open_delete_confirm(&mut mgr, "cafe-nord");

    // A subsequent "theme.changed" while still previewed & inactive keeps confirm open
    let _ = mgr.deliver_event("theme.changed", json!({ "slug": "cafe-nord" }));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"],
        json!("cafe-nord")
    );

    // Confirming delete MUST revert preview BEFORE calling remove("cafe-nord") so real ThemeService accepts it!
    bridge.clear_records();
    confirm_removal(&mut mgr);
    assert_reverted_before_removal(&bridge);
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(false)
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["count"],
        json!(5),
        "cafe-nord must be removed cleanly from catalog"
    );

    assert_selected(&mut mgr, "custom-sunset");
    open_delete_confirm(&mut mgr, "custom-sunset");
    reconcile_external_changes(&mut mgr, &bridge, themes);
}

fn confirm_removal(mgr: &mut ExtensionManager) {
    press(mgr, "Tab");
    press(mgr, "Enter");
}

fn assert_reverted_before_removal(bridge: &ThemeMockBridge) {
    let calls = bridge.all_theme_calls();
    let revert_pos = calls
        .iter()
        .position(|(m, p)| m == "preview_colors" && p.is_null());
    let remove_pos = calls
        .iter()
        .position(|(m, p)| m == "remove" && *p == json!("cafe-nord"));
    assert!(
        matches!((revert_pos, remove_pos), (Some(rev), Some(rem)) if rev < rem),
        "preview_colors(null) must run strictly before remove('cafe-nord'); got {calls:?}"
    );
}

fn reconcile_external_changes(
    mgr: &mut ExtensionManager,
    bridge: &ThemeMockBridge,
    themes: Vec<Value>,
) {
    // Make `custom-sunset` active externally while its confirmation is open.
    let mut mutated_active = themes.clone();
    mutated_active.retain(|t| t.get("slug").and_then(Value::as_str) != Some("cafe-nord"));
    for item in &mut mutated_active {
        if let Some(obj) = item.as_object_mut() {
            let is_sunset = obj.get("slug").and_then(Value::as_str) == Some("custom-sunset");
            obj.insert("is_active".to_owned(), Value::Bool(is_sunset));
            if is_sunset {
                obj.insert("deletable".to_owned(), Value::Bool(false));
            }
        }
    }
    bridge.set_themes(mutated_active);
    let _ = mgr.deliver_event("theme.changed", json!({ "slug": "custom-sunset" }));
    assert!(
        ipc_status(mgr, "theme-picker")["confirm_delete_slug"].is_null(),
        "confirm overlay must dismiss when target becomes active"
    );

    // Restore `custom-sunset` inactive, re-open confirm, then remove it externally -> confirm MUST dismiss!
    let mut restored = themes;
    restored.retain(|t| t.get("slug").and_then(Value::as_str) != Some("cafe-nord"));
    bridge.set_themes(restored.clone());
    let _ = mgr.deliver_event("theme.catalog_changed", json!({}));
    open_delete_confirm(mgr, "custom-sunset");

    restored.retain(|t| t.get("slug").and_then(Value::as_str) != Some("custom-sunset"));
    bridge.set_themes(restored);
    let _ = mgr.deliver_event("theme.catalog_changed", json!({}));
    assert!(
        ipc_status(mgr, "theme-picker")["confirm_delete_slug"].is_null(),
        "confirm overlay must dismiss when target disappears from catalog"
    );
}

#[test]
fn failed_remove_preserves_catalog_and_closes_confirm_cleanly() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);
    navigate_to_cafe_nord(&mut mgr);

    // Case 1: shell.theme.remove returns Err AND subsequent list() also fails -> keep prior state.themes!
    bridge.set_remove_outcome(MockOutcome::Error("permission denied".to_owned()));
    bridge.set_list_fail(true);
    press(&mut mgr, "Delete");
    confirm_removal(&mut mgr);

    let st_err = ipc_status(&mut mgr, "theme-picker");
    assert!(
        st_err["confirm_delete_slug"].is_null(),
        "confirm overlay must close cleanly after remove Err"
    );
    assert_eq!(st_err["confirm_choice"], json!("cancel"));
    assert_eq!(
        st_err["count"],
        json!(5),
        "failed remove + failed list must keep prior catalog intact"
    );
    assert_cafe_nord_still_selected(&st_err);

    // Case 2: shell.theme.remove returns { ok = false } with working list() -> theme stays intact!
    bridge.set_list_fail(false);
    bridge.set_remove_outcome(MockOutcome::FailTable);
    press(&mut mgr, "Delete");
    confirm_removal(&mut mgr);

    let st_fail = ipc_status(&mut mgr, "theme-picker");
    assert!(
        st_fail["confirm_delete_slug"].is_null(),
        "confirm overlay must close cleanly after remove returning ok=false"
    );
    assert_eq!(st_fail["confirm_choice"], json!("cancel"));
    assert_eq!(
        st_fail["count"],
        json!(5),
        "remove returning ok=false must not strip target from state.themes"
    );
    assert_cafe_nord_still_selected(&st_fail);
}

fn assert_cafe_nord_still_selected(status: &Value) {
    assert_eq!(status["filtered"], json!(5));
    assert_eq!(status["selected_slug"], json!("cafe-nord"));
}
