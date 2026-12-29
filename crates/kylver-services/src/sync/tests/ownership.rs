// SPDX-License-Identifier: MIT

use super::*;

#[cfg(unix)]
const LINKS: PluginFixture = PluginFixture {
    source: ManifestSource::Bundled,
    dir_name: "kylver.links",
    manifest: r#"
id = "kylver.links"
name = "Links Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[permissions]
writes = [
    "$XDG_CONFIG_HOME/linkapp/theme.conf",
    "$XDG_CONFIG_HOME/linkapp/current.conf",
    "$XDG_CONFIG_HOME/linkapp/optional.conf",
]

[defaults]
include_optional = true

[[settings_schema]]
key = "include_optional"
label = "Include Optional"
type = "bool"
"#,
    script: r#"
local Sync = {}
function Sync.reduce(ctx)
    local ops = {
        { kind = "write", path = "$XDG_CONFIG_HOME/linkapp/theme.conf", content = "accent=" .. ctx.theme.surface.accent .. "\n" },
        { kind = "symlink", path = "$XDG_CONFIG_HOME/linkapp/current.conf", target = "theme.conf" },
    }
    if ctx.settings.include_optional then
        table.insert(ops, { kind = "write", path = "$XDG_CONFIG_HOME/linkapp/optional.conf", content = "opt=1\n" })
    else
        table.insert(ops, { kind = "remove", path = "$XDG_CONFIG_HOME/linkapp/optional.conf" })
    end
    return { ops = ops }
end
return Sync
"#,
};

#[cfg(unix)]
const MODES: PluginFixture = PluginFixture {
    source: ManifestSource::Bundled,
    dir_name: "kylver.modes",
    manifest: r#"
id = "kylver.modes"
name = "Modes Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[permissions]
writes = [
    "$XDG_CONFIG_HOME/modes/block.conf",
    "$XDG_CONFIG_HOME/modes/settings.json",
    "$XDG_CONFIG_HOME/modes/config.toml",
    "$XDG_CONFIG_HOME/modes/prefs.ini",
    "$XDG_CONFIG_HOME/modes/secret.conf",
]
"#,
    script: r##"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            { kind = "managed_block", path = "$XDG_CONFIG_HOME/modes/block.conf", marker = "kylver.modes", comment = "#", content = "k = 1" },
            { kind = "merge_json", path = "$XDG_CONFIG_HOME/modes/settings.json", patch = { theme = ctx.theme.slug } },
            { kind = "merge_toml", path = "$XDG_CONFIG_HOME/modes/config.toml", patch = { theme = ctx.theme.slug } },
            { kind = "merge_ini", path = "$XDG_CONFIG_HOME/modes/prefs.ini", sections = { Settings = { theme = ctx.theme.slug } } },
            { kind = "write", path = "$XDG_CONFIG_HOME/modes/secret.conf", content = "exact-same\n", mode = 384 },
        },
    }
end
return Sync
"##,
};

#[cfg(unix)]
const HARDENED: PluginFixture = PluginFixture {
    source: ManifestSource::Bundled,
    dir_name: "kylver.hardened",
    manifest: r#"
id = "kylver.hardened"
name = "Hardened Ops"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[permissions]
writes = [
    "$XDG_CONFIG_HOME/hard/theme-a.conf",
    "$XDG_CONFIG_HOME/hard/theme-b.conf",
    "$XDG_CONFIG_HOME/hard/current.conf",
    "$XDG_CONFIG_HOME/hard/preexisting.conf",
]

[defaults]
which = "a"
drop_preexisting = false
drop_link = false

[[settings_schema]]
key = "which"
label = "Which"
type = "enum"
options = [
    { value = "a", label = "A" },
    { value = "b", label = "B" },
]

[[settings_schema]]
key = "drop_preexisting"
label = "Drop Preexisting"
type = "bool"

[[settings_schema]]
key = "drop_link"
label = "Drop Link"
type = "bool"
"#,
    script: r#"
local Sync = {}
function Sync.reduce(ctx)
    local ops = {
        { kind = "write", path = "$XDG_CONFIG_HOME/hard/theme-a.conf", content = "A\n" },
        { kind = "write", path = "$XDG_CONFIG_HOME/hard/theme-b.conf", content = "B\n" },
    }
    if ctx.settings.drop_link then
        table.insert(ops, { kind = "remove", path = "$XDG_CONFIG_HOME/hard/current.conf" })
    elseif ctx.settings.which == "a" then
        table.insert(ops, { kind = "symlink", path = "$XDG_CONFIG_HOME/hard/current.conf", target = "theme-a.conf" })
    else
        table.insert(ops, { kind = "symlink", path = "$XDG_CONFIG_HOME/hard/current.conf", target = "theme-b.conf" })
    end
    if ctx.settings.drop_preexisting then
        table.insert(ops, { kind = "remove", path = "$XDG_CONFIG_HOME/hard/preexisting.conf" })
    else
        table.insert(ops, { kind = "write", path = "$XDG_CONFIG_HOME/hard/preexisting.conf", content = "managed\n" })
    end
    return { ops = ops }
end
return Sync
"#,
};

#[cfg(unix)]
#[test]
fn symlink_and_remove_ops_respect_ownership_and_revert_cleanly() {
    let fx = TestFixture::new();
    fx.write_plugin(&LINKS);

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(MockDetectEnv::default(), reloader);
    let inputs = SyncRuntimeInputs::default();

    let cfg_dir = fx.xdg.config_home().expect("cfg").join("linkapp");
    let link_path = cfg_dir.join("current.conf");
    let opt_path = cfg_dir.join("optional.conf");

    // Initial run creates theme.conf, symlink current.conf -> theme.conf, and optional.conf
    let r1 = svc.run(None, false, &inputs).expect("run 1");
    assert_eq!(r1.targets[0].files_written, 3);
    assert_eq!(
        fs::read_link(&link_path).expect("read_link"),
        PathBuf::from("theme.conf")
    );
    assert!(opt_path.is_file());

    // Second run is a 0-write no-op (symlink already matches)
    let r2 = svc.run(None, false, &inputs).expect("run 2");
    assert_eq!(r2.targets[0].files_written, 0);

    // Disabling include_optional removes the Kylver-owned optional.conf
    svc.set_target_setting(
        "kylver.links",
        "include_optional",
        serde_json::Value::Bool(false),
    )
    .expect("disable optional");
    let r3 = svc.run(None, false, &inputs).expect("run 3");
    assert_eq!(r3.targets[0].files_written, 1);
    assert!(!opt_path.exists());

    // Revert cleans up both theme.conf and current.conf symlink
    svc.revert("kylver.links").expect("revert");
    assert!(!cfg_dir.join("theme.conf").exists());
    assert!(fs::symlink_metadata(&link_path).is_err());
}

#[cfg(unix)]
#[test]
fn bug11_and_edge18_preserves_0600_mode_and_tightens_looser_write_mode() {
    let fx = TestFixture::new();
    fx.write_plugin(&MODES);

    let dir = fx.xdg.config_home().expect("cfg").join("modes");
    fs::create_dir_all(&dir).expect("mkdir modes");
    let block = dir.join("block.conf");
    let json = dir.join("settings.json");
    let toml = dir.join("config.toml");
    let ini = dir.join("prefs.ini");
    let secret = dir.join("secret.conf");

    fs::write(&block, "user = 1\n").expect("write block");
    fs::write(&json, "{ \"keep\": true }\n").expect("write json");
    fs::write(&toml, "keep = true\n").expect("write toml");
    fs::write(&ini, "[Settings]\nkeep=1\n").expect("write ini");
    // Pre-create secret.conf with IDENTICAL bytes but looser 0o644 permissions!
    fs::write(&secret, "exact-same\n").expect("write secret");

    for p in [&block, &json, &toml, &ini] {
        fs::set_permissions(p, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    }
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).expect("chmod 0644");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(MockDetectEnv::default(), reloader);
    let inputs = SyncRuntimeInputs::default();

    // Preview flags secret.conf as changed because its mode needs tightening from 0o644 -> 0o600.
    let prev = svc.preview(None, &inputs).expect("preview");
    let secret_diff = prev.targets[0]
        .files
        .iter()
        .find(|f| f.path.ends_with("secret.conf"))
        .expect("secret diff");
    assert!(secret_diff.changed);
    assert!(secret_diff.unified_diff.contains("0o600"));

    // Run sync: all 5 ops execute; 0o600 files stay 0o600 and secret.conf tightens to 0o600!
    let r1 = svc.run(None, false, &inputs).expect("run 1");
    assert_eq!(r1.targets[0].files_written, 5);
    for p in [&block, &json, &toml, &ini, &secret] {
        let mode = fs::symlink_metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected 0o600 on {}", p.display());
    }

    // Second run is a 0-write no-op now that secret.conf is already 0o600.
    let r2 = svc.run(None, false, &inputs).expect("run 2");
    assert_eq!(r2.targets[0].files_written, 0);

    // Revert must also preserve 0o600 permissions!
    svc.revert("kylver.modes").expect("revert");
    for p in [&block, &json, &toml, &ini, &secret] {
        let mode = fs::symlink_metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "revert widened mode on {}", p.display());
    }
}

#[cfg(unix)]
#[test]
fn bug12_and_edge17_symlink_remove_conflicts_and_tampered_backup_rejection() {
    let fx = TestFixture::new();
    fx.write_plugin(&HARDENED);

    let dir = fx.xdg.config_home().expect("cfg").join("hard");
    fs::create_dir_all(&dir).expect("mkdir hard");
    let link = dir.join("current.conf");
    let preexisting = dir.join("preexisting.conf");
    fs::write(&preexisting, "original-user-content\n").expect("write preexisting");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(MockDetectEnv::default(), reloader);
    let inputs = SyncRuntimeInputs::default();

    svc.run(None, false, &inputs).expect("initial sync");
    assert_eq!(fs::read_to_string(&preexisting).expect("read"), "managed\n");

    check_link_conflict(&svc, &inputs, &link);
    check_remove_preview(&svc, &inputs);
    check_remove_with_backup(&svc, &inputs, &preexisting);
    check_tampered_backup(&fx, &dir);
}

#[cfg(unix)]
fn check_link_conflict(svc: &SyncService, inputs: &SyncRuntimeInputs, link: &Path) {
    // 1. User replaces owned symlink with a regular file -> Symlink op must report Conflict!
    fs::remove_file(link).expect("rm link");
    fs::write(link, "user-custom-regular-file\n").expect("write regular");
    svc.set_target_setting("kylver.hardened", "which", serde_json::json!("b"))
        .expect("switch to b");

    let prev_conflict = svc.preview(None, inputs).expect("preview conflict");
    let link_diff = prev_conflict.targets[0]
        .files
        .iter()
        .find(|f| f.path.ends_with("current.conf"))
        .expect("link diff");
    assert!(link_diff.conflict);

    let r_conflict = svc.run(None, false, inputs).expect("run conflict");
    assert_eq!(r_conflict.targets[0].status, SyncTargetState::Conflict);
    assert_eq!(
        fs::read_to_string(link).expect("read user regular"),
        "user-custom-regular-file\n"
    );

    // Force resolves the symlink conflict.
    svc.run(None, true, inputs).expect("force run");
    assert_eq!(
        fs::read_link(link).expect("read_link"),
        PathBuf::from("theme-b.conf")
    );
}

#[cfg(unix)]
fn check_remove_preview(svc: &SyncService, inputs: &SyncRuntimeInputs) {
    // 2. Previewing Remove on a symlink inspects read_link without following the link.
    svc.set_target_setting("kylver.hardened", "drop_link", serde_json::json!(true))
        .expect("drop_link");
    let prev_rm_link = svc.preview(None, inputs).expect("preview rm link");
    let rm_link_diff = prev_rm_link.targets[0]
        .files
        .iter()
        .find(|f| f.path.ends_with("current.conf"))
        .expect("rm link diff");
    assert!(
        rm_link_diff
            .unified_diff
            .contains("symlink -> theme-b.conf")
    );
    assert!(!rm_link_diff.conflict);
    svc.set_target_setting("kylver.hardened", "drop_link", serde_json::json!(false))
        .expect("keep link");
}

#[cfg(unix)]
fn check_remove_with_backup(svc: &SyncService, inputs: &SyncRuntimeInputs, preexisting: &Path) {
    // 3. Remove on a manually edited owned file triggers Conflict when !force.
    fs::write(preexisting, "user-edited-after-sync\n").expect("edit preexisting");
    svc.set_target_setting(
        "kylver.hardened",
        "drop_preexisting",
        serde_json::json!(true),
    )
    .expect("drop_preexisting");
    let r_rm_conflict = svc.run(None, false, inputs).expect("rm conflict");
    assert_eq!(r_rm_conflict.targets[0].status, SyncTargetState::Conflict);
    assert_eq!(
        fs::read_to_string(preexisting).expect("preserved"),
        "user-edited-after-sync\n"
    );

    // 4. Remove on an unedited file that existed_before restores original backup instead of deleting!
    fs::write(preexisting, "managed\n").expect("restore managed bytes");
    let r_rm_restore = svc.run(None, false, inputs).expect("rm restore");
    assert_eq!(r_rm_restore.targets[0].status, SyncTargetState::Ok);
    assert_eq!(
        fs::read_to_string(preexisting).expect("restored original"),
        "original-user-content\n"
    );
}

#[cfg(unix)]
fn check_tampered_backup(fx: &TestFixture, dir: &Path) {
    // 5. Tampering ledger backup_path to point outside backups_dir is rejected on revert!
    let outside_victim = fx.tmp.path().join("outside-victim.txt");
    fs::write(&outside_victim, "DO NOT READ OR DELETE").expect("write victim");
    let mut ledger = SyncLedger::load_from_path(&fx.ledger_path).expect("load ledger");
    let entry = ledger
        .targets
        .get_mut("kylver.hardened")
        .expect("hardened entry");
    let theme_a_key = dir.join("theme-a.conf").to_string_lossy().into_owned();
    let rec = entry
        .owned_files
        .get_mut(&theme_a_key)
        .expect("theme-a rec");
    rec.existed_before = true;
    rec.backup_path = Some(outside_victim.to_string_lossy().into_owned());
    ledger.save_to_path(&fx.ledger_path).expect("save tampered");

    // Reload service to load tampered ledger from disk.
    let svc_tampered =
        fx.build_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    let revert_err = svc_tampered
        .revert("kylver.hardened")
        .expect_err("tampered outside backup_path must be rejected");
    assert!(matches!(revert_err, ServiceError::PermissionDenied(_)));
    assert_eq!(
        fs::read_to_string(&outside_victim).expect("victim intact"),
        "DO NOT READ OR DELETE"
    );
}
