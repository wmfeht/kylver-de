// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn first_sync_writes_files_backups_ledger_and_second_run_is_zero_write_noop() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);

    let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
    let kitty_conf = kitty_dir.join("kitty.conf");
    fs::write(&kitty_conf, "# user kitty config\nfont_size 13\n").expect("write kitty.conf");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(
        MockDetectEnv::default().with_binary("kitty"),
        Arc::clone(&reloader),
    );
    let inputs = SyncRuntimeInputs::default();

    // First run writes both files, creates ledger + backup, fires 1 reload.
    let first = svc.run(None, false, &inputs).expect("first sync");
    assert_eq!(first.targets.len(), 1);
    assert_eq!(first.targets[0].target_id, "kylver.kitty");
    assert_eq!(first.targets[0].status, SyncTargetState::Ok);
    let target = &first.targets[0];
    assert_eq!(target.files_written, 2);
    assert_eq!(target.reloads_fired, 1);
    assert_kitty_signal(&reloader);
    assert!(fx.ledger_path.is_file());
    assert!(kitty_dir.join("kylver-theme.conf").is_file());

    check_first_touch(&fx, &kitty_conf, &kitty_dir);
    // Second identical run writes 0 files, fires 0 reloads, and does not rewrite sync-state.json.
    #[cfg(unix)]
    let ledger_ino_before = {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(&fx.ledger_path)
            .expect("ledger metadata before")
            .ino()
    };
    let second = svc.run(None, false, &inputs).expect("second sync");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let ledger_ino_after = fs::metadata(&fx.ledger_path)
            .expect("ledger metadata after")
            .ino();
        assert_eq!(
            ledger_ino_before, ledger_ino_after,
            "no-op sync run must not rewrite sync-state.json"
        );
    }
    assert_eq!(second.targets.len(), 1);
    assert_eq!(second.targets[0].status, SyncTargetState::Skipped);
    let target = &second.targets[0];
    assert_eq!(target.files_written, 0);
    assert_eq!(target.files_unchanged, 2);
    assert_eq!(target.reloads_fired, 0);
    let signals = reloader.recorded_signals();
    assert_eq!(signals.len(), 1);
}

fn assert_kitty_signal(reloader: &MockReloadRunner) {
    assert_eq!(reloader.recorded_signals().len(), 1);
    assert_eq!(
        reloader.recorded_signals()[0],
        ("kitty".to_owned(), SyncSignalKind::Usr1)
    );
}

fn check_first_touch(fx: &TestFixture, kitty_conf: &Path, kitty_dir: &Path) {
    let ledger = SyncLedger::load_from_path(&fx.ledger_path).expect("load ledger");
    let kitty_entry = ledger.targets.get("kylver.kitty").expect("kitty ledger");
    let conf_rec = kitty_entry
        .owned_files
        .get(&kitty_conf.to_string_lossy().to_string())
        .expect("kitty.conf record");
    assert!(conf_rec.existed_before);
    let backup = conf_rec.backup_path.as_ref().expect("backup path created");
    assert!(Path::new(backup).is_file());

    let theme_rec = kitty_entry
        .owned_files
        .get(
            &kitty_dir
                .join("kylver-theme.conf")
                .to_string_lossy()
                .to_string(),
        )
        .expect("kylver-theme.conf record");
    assert!(!theme_rec.existed_before);
    assert!(theme_rec.backup_path.is_none());
}

#[test]
fn manual_edit_to_write_file_triggers_conflict_and_force_overwrites() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);

    let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
    let theme_file = kitty_dir.join("kylver-theme.conf");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(
        MockDetectEnv::default().with_binary("kitty"),
        Arc::clone(&reloader),
    );
    let inputs = SyncRuntimeInputs::default();

    svc.run(None, false, &inputs).expect("first sync");
    let synced_text = fs::read_to_string(&theme_file).expect("read");

    // User manually edits the Kylver-owned write file
    let manual = format!("{synced_text}# user custom tweak\n");
    fs::write(&theme_file, &manual).expect("manual edit");

    // Next sync without force pauses with Conflict and does NOT clobber
    let conflict_run = svc.run(None, false, &inputs).expect("conflict sync");
    assert_eq!(conflict_run.targets[0].status, SyncTargetState::Conflict);
    assert_eq!(conflict_run.targets[0].files_written, 0);
    assert_eq!(conflict_run.targets[0].conflicts.len(), 1);
    let preserved = fs::read_to_string(&theme_file).expect("read");
    assert_eq!(preserved, manual);

    // Preview flags conflict=true without touching disk
    let preview = svc.preview(Some("kylver.kitty"), &inputs).expect("preview");
    let diff_entry = preview.targets[0]
        .files
        .iter()
        .find(|f| f.path.ends_with("kylver-theme.conf"))
        .expect("theme file diff");
    assert!(diff_entry.conflict);
    assert!(diff_entry.changed);
    assert!(diff_entry.unified_diff.contains("-# user custom tweak"));

    // Force sync overwrites cleanly and updates ledger
    let forced = svc.run(None, true, &inputs).expect("force sync");
    assert_eq!(forced.targets[0].status, SyncTargetState::Ok);
    assert_eq!(forced.targets[0].files_written, 1);
    assert!(forced.targets[0].conflicts.is_empty());
    let restored = fs::read_to_string(&theme_file).expect("read");
    assert_eq!(restored, synced_text);
}

#[test]
fn preview_produces_unified_diff_with_zero_fs_mutations() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);

    let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
    let kitty_conf = kitty_dir.join("kitty.conf");
    let orig_conf = "font_size 11\n";
    fs::write(&kitty_conf, orig_conf).expect("write kitty.conf");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(
        MockDetectEnv::default().with_binary("kitty"),
        Arc::clone(&reloader),
    );
    let inputs = SyncRuntimeInputs::default();

    let preview = svc.preview(None, &inputs).expect("preview");
    assert_eq!(preview.targets.len(), 1);
    let t = &preview.targets[0];
    assert_eq!(t.files.len(), 2);
    assert!(
        t.files
            .iter()
            .all(|f| f.changed && !f.unified_diff.is_empty())
    );
    assert_eq!(t.reloads, vec!["signal kitty USR1".to_owned()]);

    check_preview_side_effects(&kitty_dir, &kitty_conf, orig_conf, &fx);
    assert!(reloader.recorded_signals().is_empty());
}

fn check_preview_side_effects(
    kitty_dir: &Path,
    kitty_conf: &Path,
    orig_conf: &str,
    fx: &TestFixture,
) {
    // Zero FS mutations, zero ledger created, zero reloads fired
    assert!(!kitty_dir.join("kylver-theme.conf").exists());
    assert_eq!(fs::read_to_string(kitty_conf).expect("read"), orig_conf);
    assert!(!fx.ledger_path.exists());
}

#[test]
fn revert_deletes_created_files_strips_managed_blocks_restores_backups_and_clears_ledger() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);
    fx.write_plugin(&EDITORS);

    let cfg = fx.xdg.config_home().expect("cfg");
    fs::create_dir_all(cfg.join("kitty")).expect("mkdir kitty");
    fs::create_dir_all(cfg.join("zed")).expect("mkdir zed");

    let kitty_conf = cfg.join("kitty/kitty.conf");
    let kitty_orig = "# user kitty\nfont_size 12\n";
    fs::write(&kitty_conf, kitty_orig).expect("write kitty.conf");

    let zed_json = cfg.join("zed/settings.json");
    let zed_orig = "{\n  // original comment\n  \"vim_mode\": true\n}\n";
    fs::write(&zed_json, zed_orig).expect("write zed");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(
        MockDetectEnv::default()
            .with_binary("kitty")
            .with_binary("zed"),
        Arc::clone(&reloader),
    );
    let inputs = SyncRuntimeInputs::default();

    svc.run(None, false, &inputs).expect("sync");
    assert!(cfg.join("kitty/kylver-theme.conf").is_file());

    // User adds an extra line outside managed block after sync
    let mut edited_kitty = fs::read_to_string(&kitty_conf).expect("read kitty");
    edited_kitty.push_str("# added after sync\n");
    fs::write(&kitty_conf, &edited_kitty).expect("write edited kitty");

    // Revert kitty: deletes kylver-theme.conf, strips managed block while preserving post-sync user line
    let kitty_rev = svc.revert("kylver.kitty").expect("revert kitty");
    assert_eq!(kitty_rev.status, SyncTargetState::Ok);
    assert!(!cfg.join("kitty/kylver-theme.conf").exists());
    let after_kitty = fs::read_to_string(&kitty_conf).expect("read after revert");
    assert!(!after_kitty.contains("BEGIN KYLVER SYNC"));
    assert!(after_kitty.contains("font_size 12"));
    assert!(after_kitty.contains("# added after sync"));

    // Revert editors: restores original JSONC file verbatim from backup
    let ed_rev = svc.revert("kylver.editors").expect("revert editors");
    assert_eq!(ed_rev.status, SyncTargetState::Ok);
    assert_eq!(fs::read_to_string(&zed_json).expect("read zed"), zed_orig);

    // Ledger cleared of both targets
    let ledger = SyncLedger::load_from_path(&fx.ledger_path).expect("load ledger");
    assert!(ledger.targets.is_empty());
}

#[test]
fn explicit_one_time_run_and_preview_preserve_global_pause_and_target_disable() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);
    let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
    let theme_file = kitty_dir.join("kylver-theme.conf");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(
        MockDetectEnv::default().with_binary("kitty"),
        Arc::clone(&reloader),
    );
    let inputs = SyncRuntimeInputs::default();

    svc.run(None, false, &inputs).expect("initial sync");
    let manual = "# manual edit\n";
    fs::write(&theme_file, manual).expect("manual edit");

    svc.set_enabled(false).expect("pause global sync");
    assert!(
        svc.run(None, false, &inputs)
            .expect("global run paused")
            .targets
            .is_empty()
    );
    let preview = svc
        .preview(Some("kylver.kitty"), &inputs)
        .expect("preview while paused");
    assert_eq!(preview.targets.len(), 1);
    assert_eq!(fs::read_to_string(&theme_file).expect("read"), manual);

    let conflict = svc
        .run(Some("kylver.kitty"), false, &inputs)
        .expect("non-force paused run");
    assert_eq!(conflict.targets[0].status, SyncTargetState::Conflict);
    assert_eq!(fs::read_to_string(&theme_file).expect("read"), manual);
    assert!(!svc.status_snapshot().enabled);

    let forced = svc
        .run(Some("kylver.kitty"), true, &inputs)
        .expect("force paused run");
    assert_eq!(forced.targets[0].status, SyncTargetState::Ok);
    assert!(!svc.status_snapshot().enabled);

    svc.set_enabled(true).expect("resume global sync");
    svc.set_target_mode("kylver.kitty", SyncTargetMode::Disabled)
        .expect("disable target");
    fs::write(&theme_file, manual).expect("manual edit again");

    assert!(
        svc.run(None, false, &inputs)
            .expect("global run skips disabled")
            .targets
            .is_empty()
    );
    let preview_disabled = svc
        .preview(Some("kylver.kitty"), &inputs)
        .expect("preview disabled target");
    assert_eq!(preview_disabled.targets.len(), 1);
    assert!(!preview_disabled.targets[0].active);
    assert_eq!(fs::read_to_string(&theme_file).expect("read"), manual);

    let forced_disabled = svc
        .run(Some("kylver.kitty"), true, &inputs)
        .expect("force disabled target");
    assert_eq!(forced_disabled.targets[0].status, SyncTargetState::Ok);
    let snap = svc.status_snapshot();
    let kitty = snap
        .targets
        .iter()
        .find(|t| t.id == "kylver.kitty")
        .expect("kitty status");
    assert_eq!(kitty.mode, SyncTargetMode::Disabled);
    assert!(!kitty.active);
    assert_eq!(kitty.status, SyncTargetState::Disabled);
}
