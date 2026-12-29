// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn refresh_launcher_with_malformed_pins_preserves_existing_pins() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let app_dir = paths.app_dirs[0].clone();
    let pins_path = paths.pins.clone().expect("pins path");
    fs::create_dir_all(&app_dir).expect("mkdir apps");
    fs::create_dir_all(pins_path.parent().expect("pins parent")).expect("mkdir pins parent");
    fs::write(
        app_dir.join("foot.desktop"),
        "[Desktop Entry]\nType=Application\nName=Foot\nExec=foot\n",
    )
    .expect("write foot desktop");
    fs::write(
        app_dir.join("custom.desktop"),
        "[Desktop Entry]\nType=Application\nName=Custom\nExec=custom\n",
    )
    .expect("write custom desktop");
    fs::write(&pins_path, "pinned = [\"app:custom.desktop\"]\n").expect("write valid pins");

    let hub = ServiceHub::with_paths(paths);
    let initial = hub.refresh_launcher_with_report();
    assert!(
        initial.errors.is_empty(),
        "unexpected errors: {:?}",
        initial.errors
    );
    let expected_pins = hub.snapshot().launcher.pins.clone();
    assert!(expected_pins.is_pinned("app:custom.desktop"));
    assert!(!expected_pins.is_pinned("app:foot.desktop"));

    fs::write(&pins_path, "not valid = [toml").expect("write malformed pins");
    let failed = hub.refresh_launcher_with_report();
    assert!(
        failed.errors.iter().any(|err| err.contains("pins.toml")),
        "expected pins.toml error, got {:?}",
        failed.errors
    );
    assert_eq!(hub.snapshot().launcher.pins, expected_pins);
}

#[test]
fn toggle_pin_enforces_shelf_capacity_and_allows_unpinning_when_full() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let app_dir = paths.app_dirs[0].clone();
    let pins_path = paths.pins.clone().expect("pins path");
    fs::create_dir_all(&app_dir).expect("mkdir apps");
    fs::create_dir_all(pins_path.parent().expect("pins parent")).expect("mkdir pins parent");
    fs::write(&pins_path, "version = 2\nentries = []\n").expect("write empty pins");
    for n in 1..=11 {
        fs::write(
            app_dir.join(format!("app-{n}.desktop")),
            format!("[Desktop Entry]\nType=Application\nName=App {n}\nExec=app-{n}\n"),
        )
        .expect("write desktop entry");
    }

    let hub = ServiceHub::with_paths(paths);
    let report = hub.refresh_launcher_with_report();
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    let item_ids: Vec<String> = (1..=11).map(|n| format!("apps.app-{n}")).collect();
    for id in &item_ids[..10] {
        assert!(hub.pin_item(id).expect("pin within capacity"));
    }
    let eleventh = &item_ids[10];
    let err = hub
        .toggle_pin(eleventh)
        .expect_err("11th available pin must be rejected");
    assert!(
        matches!(err, ServiceError::Config(ref msg) if msg.contains("Pin shelf is full (10/10)")),
        "unexpected error: {err:?}"
    );
    assert!(!hub.snapshot().launcher.pins.is_pinned(eleventh));
    let persisted = PinStore::load(&pins_path).expect("load pins.toml");
    assert!(!persisted.is_pinned(eleventh));
    assert_eq!(persisted.entries().len(), 10);

    assert!(
        !hub.toggle_pin(&item_ids[9])
            .expect("unpinning while full must succeed")
    );
    assert!(!hub.snapshot().launcher.pins.is_pinned(&item_ids[9]));
    assert!(
        hub.toggle_pin(eleventh)
            .expect("pinning after freeing a slot must succeed")
    );
    assert!(hub.snapshot().launcher.pins.is_pinned(eleventh));
}

#[test]
fn concurrent_pin_updates_do_not_lose_entries() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let app_dir = paths.app_dirs[0].clone();
    let pins_path = paths.pins.clone().expect("pins path");
    fs::create_dir_all(&app_dir).expect("mkdir apps");
    fs::create_dir_all(pins_path.parent().expect("pins parent")).expect("mkdir pins parent");
    fs::write(&pins_path, "version = 2\nentries = []\n").expect("write empty pins");
    for n in 1..=8 {
        fs::write(
            app_dir.join(format!("app-{n}.desktop")),
            format!("[Desktop Entry]\nType=Application\nName=App {n}\nExec=app-{n}\n"),
        )
        .expect("write desktop entry");
    }

    let hub = Arc::new(ServiceHub::with_paths(paths));
    let report = hub.refresh_launcher_with_report();
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    let barrier = Arc::new(std::sync::Barrier::new(8));
    let handles: Vec<_> = (1..=8)
        .map(|n| {
            let hub = Arc::clone(&hub);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                hub.pin_item(&format!("apps.app-{n}"))
                    .expect("concurrent pin_item must succeed")
            })
        })
        .collect();
    for handle in handles {
        assert!(handle.join().expect("thread join"));
    }

    let mem_pins = hub.snapshot().launcher.pins.clone();
    let disk_pins = PinStore::load(&pins_path).expect("load persisted pins.toml");
    for n in 1..=8 {
        let id = format!("apps.app-{n}");
        assert!(mem_pins.is_pinned(&id), "missing {id} in memory");
        assert!(disk_pins.is_pinned(&id), "missing {id} on disk");
    }
    assert_eq!(mem_pins.entries().len(), 8);
    assert_eq!(disk_pins.entries().len(), 8);
}

#[test]
fn pin_and_restore_reject_whitespace_padded_and_empty_ids_when_shelf_full() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let app_dir = paths.app_dirs[0].clone();
    let pins_path = paths.pins.clone().expect("pins path");
    fs::create_dir_all(&app_dir).expect("mkdir apps");
    fs::create_dir_all(pins_path.parent().expect("pins parent")).expect("mkdir pins parent");
    fs::write(&pins_path, "version = 2\nentries = []\n").expect("write empty pins");
    for n in 1..=11 {
        fs::write(
            app_dir.join(format!("app-{n}.desktop")),
            format!("[Desktop Entry]\nType=Application\nName=App {n}\nExec=app-{n}\n"),
        )
        .expect("write desktop entry");
    }

    let hub = ServiceHub::with_paths(paths);
    let report = hub.refresh_launcher_with_report();
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    for n in 1..=10 {
        assert!(
            hub.pin_item(&format!("apps.app-{n}"))
                .expect("pin within capacity")
        );
    }

    assert!(
        !hub.pin_item("   ")
            .expect("whitespace-only pin_item is no-op")
    );
    let padded_err = hub
        .pin_item(" apps.app-11 ")
        .expect_err("whitespace-padded 11th pin must be rejected");
    assert!(
        matches!(padded_err, ServiceError::Config(ref msg) if msg.contains("Pin shelf is full (10/10)")),
        "unexpected error: {padded_err:?}"
    );

    let empty_removed = RemovedPin {
        id: "   ".to_owned(),
        label: None,
        folder_id: None,
        index: 0,
    };
    assert!(
        !hub.restore_pin(&empty_removed)
            .expect("whitespace-only restore_pin is no-op")
    );

    let padded_removed = RemovedPin {
        id: " apps.app-11 ".to_owned(),
        label: None,
        folder_id: None,
        index: 0,
    };
    let restore_err = hub
        .restore_pin(&padded_removed)
        .expect_err("whitespace-padded 11th restore_pin must be rejected");
    assert!(
        matches!(restore_err, ServiceError::Config(ref msg) if msg.contains("Pin shelf is full (10/10)")),
        "unexpected error: {restore_err:?}"
    );

    let persisted = PinStore::load(&pins_path).expect("load pins.toml");
    assert!(!persisted.is_pinned("apps.app-11"));
    assert_eq!(persisted.entries().len(), 10);
}

#[test]
fn refresh_preserves_pins_when_write_commits_after_disk_read() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let app_dir = paths.app_dirs[0].clone();
    let pins_path = paths.pins.clone().expect("pins path");
    fs::create_dir_all(&app_dir).expect("mkdir apps");
    fs::create_dir_all(pins_path.parent().expect("pins parent")).expect("mkdir pins parent");
    fs::write(&pins_path, "version = 2\nentries = []\n").expect("write empty pins");
    for n in 1..=2 {
        fs::write(
            app_dir.join(format!("app-{n}.desktop")),
            format!("[Desktop Entry]\nType=Application\nName=App {n}\nExec=app-{n}\n"),
        )
        .expect("write desktop entry");
    }

    let hub = ServiceHub::with_paths(paths);
    let initial = hub.refresh_launcher_with_report();
    assert!(initial.errors.is_empty(), "errors: {:?}", initial.errors);
    assert!(hub.pin_item("apps.app-1").expect("pin app-1"));

    let rev_before = hub
        .inner
        .pins_write_rev
        .load(std::sync::atomic::Ordering::Acquire);
    let mut stale_snapshot = (*hub.snapshot().launcher).clone();
    assert!(stale_snapshot.pins.is_pinned("apps.app-1"));
    assert!(!stale_snapshot.pins.is_pinned("apps.app-2"));

    assert!(hub.pin_item("apps.app-2").expect("pin app-2"));
    let rev_after = hub
        .inner
        .pins_write_rev
        .load(std::sync::atomic::Ordering::Acquire);
    assert!(rev_after > rev_before);

    hub.inner.apply_launcher_refresh(
        &mut stale_snapshot,
        crate::hub::launch::RefreshRevs {
            pins: Some(rev_before),
            overrides: None,
            keep_command_history: true,
        },
    );
    let current = hub.snapshot().launcher.pins.clone();
    assert!(current.is_pinned("apps.app-1"));
    assert!(current.is_pinned("apps.app-2"));

    let mut fresh_snapshot = (*hub.snapshot().launcher).clone();
    assert!(fresh_snapshot.pins.unpin("apps.app-1"));
    hub.inner.apply_launcher_refresh(
        &mut fresh_snapshot,
        crate::hub::launch::RefreshRevs {
            pins: Some(rev_after),
            overrides: None,
            keep_command_history: true,
        },
    );
    let after_fresh = hub.snapshot().launcher.pins.clone();
    assert!(!after_fresh.is_pinned("apps.app-1"));
    assert!(after_fresh.is_pinned("apps.app-2"));
}

fn setup_strata_hub() -> (tempfile::TempDir, ServicePaths, PathBuf, ServiceHub) {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let app_dir = paths.app_dirs[0].clone();
    let pins_path = paths.pins.clone().expect("pins path");
    fs::create_dir_all(&app_dir).expect("mkdir apps");
    fs::create_dir_all(pins_path.parent().expect("pins parent")).expect("mkdir config");
    fs::write(
        &pins_path,
        "version = 2\n[[entries]]\nkind = \"item\"\nid = \"apps.strata\"\nlabel = \"Legacy Pin\"\n",
    )
    .expect("write pins");
    let desktop_path = app_dir.join("strata.desktop");
    fs::write(
        &desktop_path,
        "[Desktop Entry]\nType=Application\nName=Strata\nGenericName=Code Editor\nExec=strata --open\n",
    )
    .expect("write strata.desktop");
    let hub = ServiceHub::with_paths(paths.clone());
    assert!(hub.refresh_launcher_with_report().errors.is_empty());
    (tmp, paths, desktop_path, hub)
}

fn projects_override() -> crate::AppOverride {
    crate::AppOverride {
        display_name: Some("  Projects  ".to_owned()),
        icon: Some("git-branch".to_owned()),
        color: Some("gold".to_owned()),
    }
}

fn menu_label(hub: &ServiceHub, id: &str) -> Option<String> {
    hub.snapshot()
        .launcher
        .menu_tree
        .get(id)
        .map(|m| m.label.clone())
}

#[test]
fn app_override_search_hits_custom_name_and_original_secondary_context() {
    let (_tmp, _paths, _desktop_path, hub) = setup_strata_hub();
    assert_eq!(
        menu_label(&hub, "apps.strata").as_deref(),
        Some("Legacy Pin")
    );

    hub.set_app_override("strata", projects_override())
        .expect("save override");
    let snap = hub.snapshot().launcher.clone();
    let prj_rows = snap.search("root", "prj", true);
    let prj = prj_rows
        .iter()
        .find(|r| r.item_id == "apps.strata")
        .expect("prj finds renamed Strata");
    assert_eq!(prj.label, "Projects");
    assert!(!prj.match_ranges.is_empty());
    assert!(matches!(
        &prj.action_kind,
        crate::LauncherActionKind::LaunchApp { app_id, exec, .. }
            if app_id == "strata" && exec == "strata --open"
    ));

    let orig_rows = snap.search("root", "Strata", true);
    let orig_hits: Vec<_> = orig_rows
        .iter()
        .filter(|r| r.item_id == "apps.strata")
        .collect();
    assert_eq!(orig_hits.len(), 1);
    assert!(orig_hits[0].match_ranges.is_empty());
    assert!(orig_hits[0].detail.contains("Matches \"Strata\""));
    assert!(!orig_hits[0].detail_match_ranges.is_empty());
}

#[test]
fn app_override_survives_unpin_reinstall_theme_change_and_clear() {
    let (_tmp, paths, desktop_path, hub) = setup_strata_hub();
    let overrides_path = paths.app_overrides.clone().expect("overrides path");
    hub.set_app_override("strata", projects_override())
        .expect("save override");

    assert!(hub.unpin_item("apps.strata").expect("unpin"));
    fs::remove_file(&desktop_path).expect("remove desktop");
    let _ = hub.refresh_launcher_with_report();
    assert!(
        hub.snapshot()
            .launcher
            .app_overrides
            .get("strata")
            .is_some()
    );

    fs::write(
        &desktop_path,
        "[Desktop Entry]\nType=Application\nName=Strata\nGenericName=Code Editor\nExec=strata --open\n",
    )
    .expect("reinstall desktop");
    let _ = hub.refresh_launcher_with_report();
    let reloaded = hub
        .snapshot()
        .launcher
        .menu_tree
        .get("apps.strata")
        .cloned()
        .expect("strata back");
    assert_eq!(reloaded.label, "Projects");
    assert_eq!(reloaded.icon_override.as_deref(), Some("git-branch"));
    assert_eq!(reloaded.color_override.as_deref(), Some("gold"));

    let raw_toml = fs::read_to_string(&overrides_path).expect("read overrides toml");
    assert!(raw_toml.contains("color = \"gold\""));
    let _ = hub.apply_theme_preset("nord");
    assert_eq!(
        hub.snapshot()
            .launcher
            .app_overrides
            .get("strata")
            .and_then(|o| o.color.as_deref()),
        Some("gold")
    );

    assert!(hub.clear_app_override("strata").expect("clear override"));
    assert!(
        crate::AppOverrideStore::load(&overrides_path)
            .expect("load")
            .is_empty()
    );
}

fn make_test_app(id: &str, name: &str, exec: &str) -> crate::DesktopApp {
    crate::DesktopApp {
        id: format!("apps.{id}"),
        desktop_id: id.to_owned(),
        name: name.to_owned(),
        generic_name: String::new(),
        comment: String::new(),
        exec: exec.to_owned(),
        raw_exec: exec.to_owned(),
        icon_name: id.to_owned(),
        icon_path: None,
        keywords: Vec::new(),
        categories: Vec::new(),
        terminal: false,
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge: crate::AppBadge::None,
        desktop_file: PathBuf::from(format!("/usr/share/applications/{id}.desktop")),
    }
}

#[test]
fn duplicate_custom_display_names_are_disambiguated_without_merging_targets() {
    let apps = vec![
        make_test_app("strata", "Strata", "strata"),
        make_test_app("other", "Other Tool", "other-tool"),
    ];
    let mut tree = crate::build_kylver_menu_tree(&apps, &[] as &[&str]);
    let mut overrides = crate::AppOverrideStore::new();
    for id in ["strata", "other"] {
        overrides.set(
            id,
            crate::AppOverride {
                display_name: Some("Projects".to_owned()),
                icon: None,
                color: None,
            },
        );
    }
    let pins = PinStore::default();
    crate::apply_app_overrides_to_menu_tree(&mut tree, &apps, &pins, &overrides);
    let rows = crate::launcher::build_display_rows(&crate::launcher::DisplayRowRequest {
        tree: &tree,
        pins: &pins,
        open_windows: &[],
        recent_files: &[],
        active_menu: "root",
        query: "Projects",
        show_open_windows: false,
    });
    assert_eq!(rows.len(), 2);
    let strata_row = rows
        .iter()
        .find(|r| r.item_id == "apps.strata")
        .expect("strata row");
    let other_row = rows
        .iter()
        .find(|r| r.item_id == "apps.other")
        .expect("other row");
    assert!(strata_row.detail.contains("Strata"));
    assert!(other_row.detail.contains("Other Tool"));
    assert_ne!(strata_row.action_kind, other_row.action_kind);
}

#[test]
fn duplicate_custom_and_original_labels_disambiguate_by_app_id_and_segments() {
    let apps = vec![
        make_test_app("org.example.alpha", "Docs", "alpha"),
        make_test_app("org.example.beta", "Docs", "beta"),
    ];
    let mut tree = crate::build_kylver_menu_tree(&apps, &[] as &[&str]);
    // Put "org.example.alpha" inside a word in detail to prove segment matching is used.
    if let Some(entry) = tree.items.get_mut("apps.org.example.alpha") {
        entry.description = "notorg.example.alphalike".to_owned();
    }
    let mut overrides = crate::AppOverrideStore::new();
    for id in ["org.example.alpha", "org.example.beta"] {
        overrides.set(
            id,
            crate::AppOverride {
                display_name: Some("Manual".to_owned()),
                icon: None,
                color: None,
            },
        );
    }
    let pins = PinStore::default();
    crate::apply_app_overrides_to_menu_tree(&mut tree, &apps, &pins, &overrides);
    let rows = crate::launcher::build_display_rows(&crate::launcher::DisplayRowRequest {
        tree: &tree,
        pins: &pins,
        open_windows: &[],
        recent_files: &[],
        active_menu: "root",
        query: "Manual",
        show_open_windows: false,
    });
    assert_eq!(rows.len(), 2);
    let alpha_row = rows
        .iter()
        .find(|r| r.item_id == "apps.org.example.alpha")
        .expect("alpha row");
    let beta_row = rows
        .iter()
        .find(|r| r.item_id == "apps.org.example.beta")
        .expect("beta row");
    assert!(
        alpha_row
            .detail
            .split(" · ")
            .any(|seg| seg == "org.example.alpha"),
        "expected exact app_id segment in {:?}",
        alpha_row.detail
    );
    assert!(
        beta_row
            .detail
            .split(" · ")
            .any(|seg| seg == "org.example.beta"),
        "expected exact app_id segment in {:?}",
        beta_row.detail
    );
}
