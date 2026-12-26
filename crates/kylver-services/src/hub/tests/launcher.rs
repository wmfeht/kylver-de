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

    hub.inner
        .apply_launcher_refresh(&mut stale_snapshot, true, Some(rev_before));
    let current = hub.snapshot().launcher.pins.clone();
    assert!(current.is_pinned("apps.app-1"));
    assert!(current.is_pinned("apps.app-2"));

    let mut fresh_snapshot = (*hub.snapshot().launcher).clone();
    assert!(fresh_snapshot.pins.unpin("apps.app-1"));
    hub.inner
        .apply_launcher_refresh(&mut fresh_snapshot, true, Some(rev_after));
    let after_fresh = hub.snapshot().launcher.pins.clone();
    assert!(!after_fresh.is_pinned("apps.app-1"));
    assert!(after_fresh.is_pinned("apps.app-2"));
}
