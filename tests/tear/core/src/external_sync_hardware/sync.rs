// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use kylver_luau::{ManagedBlockPlacement, SyncScalar};
use kylver_services::sync::{
    SyncLedger, TargetLedgerEntry, apply_ini_merge, apply_json_merge, apply_managed_block,
    apply_toml_merge, create_first_touch_backup, resolve_safe_symlink_destination,
    sanitize_target_dir_name, strip_jsonc_comments_and_trailing_commas, strip_managed_block,
    verify_safe_write_target,
};
use kylver_tokens::XdgEnv;
use serde_json::{Map, Value, json};
use tear_host::Failure;

use super::EshApp;

pub(super) struct ManagedBlockSpec {
    pub existing: String,
    pub marker: String,
    pub comment: String,
    pub content: String,
    pub top: bool,
}

pub(super) struct SandboxSpec {
    pub target_id: String,
    pub symlink_escape: bool,
    pub forbidden_target: bool,
}

pub(super) fn seed_sandbox(home: &Path, xdg: &XdgEnv, backups_dir: &Path) -> Result<(), Failure> {
    let app_cfg = home.join(".config/myapp");
    let outside = home.parent().unwrap_or(home).join("outside");
    let kylver_cfg = xdg
        .kylver_config_dir()
        .unwrap_or_else(|| home.join(".config/kylver"));
    for dir in [&app_cfg, &outside, backups_dir, &kylver_cfg] {
        fs::create_dir_all(dir).map_err(|e| Failure::assert("mkdir-sync-seed", format!("{e}")))?;
    }
    fs::write(app_cfg.join("settings.conf"), "user=1\n")
        .map_err(|e| Failure::assert("write-sync-seed", format!("{e}")))?;
    fs::write(outside.join("secret.txt"), "top-secret\n")
        .map_err(|e| Failure::assert("write-outside-seed", format!("{e}")))?;
    #[cfg(unix)]
    {
        let _ = std::os::unix::fs::symlink(&outside, home.join(".config/escape-dir"));
        let _ = std::os::unix::fs::symlink(
            outside.join("secret.txt"),
            app_cfg.join("escape-file.conf"),
        );
    }
    Ok(())
}

pub(super) fn check_ini(app: &mut EshApp, existing: Option<&str>, theme: &str, font_size: i64) {
    let mut sections = BTreeMap::new();
    let mut general = BTreeMap::new();
    general.insert("theme".to_owned(), SyncScalar::String(theme.to_owned()));
    general.insert("font_size".to_owned(), SyncScalar::Int(font_size));
    sections.insert("General".to_owned(), general);

    let once = apply_ini_merge(existing, &sections);
    let twice = apply_ini_merge(Some(&once), &sections);
    if once != twice {
        app.err = Some((
            "ini-merge-idempotent".to_owned(),
            format!("apply_ini_merge not idempotent:\n1={once:?}\n2={twice:?}"),
        ));
    }
}

pub(super) fn check_json(
    app: &mut EshApp,
    existing: Option<&str>,
    accent: &str,
    drop_legacy: bool,
) {
    app.err = verify_json_merge(existing, accent, drop_legacy).err();
}

fn verify_json_merge(
    existing: Option<&str>,
    accent: &str,
    drop_legacy: bool,
) -> Result<(), (String, String)> {
    let mut patch = Map::new();
    patch.insert("accent".to_owned(), json!(accent));
    if drop_legacy {
        patch.insert("legacy".to_owned(), Value::Null);
    }
    patch.insert("ui".to_owned(), json!({ "enabled": true }));

    let once = match apply_json_merge(existing, &patch) {
        Ok(s) => s,
        Err(_) if existing.is_some_and(|e| e.trim_start().starts_with('[')) => return Ok(()),
        Err(e) => return Err(("json-merge-ok".to_owned(), format!("{e}"))),
    };
    let twice = apply_json_merge(Some(&once), &patch)
        .map_err(|e| ("json-merge-second".to_owned(), format!("{e}")))?;
    compare_jsonc_semantics(&once, &twice)
}

fn compare_jsonc_semantics(a: &str, b: &str) -> Result<(), (String, String)> {
    let j1 = strip_jsonc_comments_and_trailing_commas(a)
        .map_err(|e| ("jsonc-strip-valid".to_owned(), format!("{e}")))?;
    let j2 = strip_jsonc_comments_and_trailing_commas(b)
        .map_err(|e| ("jsonc-strip-valid".to_owned(), format!("{e}")))?;
    let v1: Option<Value> = serde_json::from_str(&j1).ok();
    let v2: Option<Value> = serde_json::from_str(&j2).ok();
    if v1 != v2 {
        return Err((
            "json-merge-idempotent".to_owned(),
            format!("JSON merge semantic output differed: {j1} vs {j2}"),
        ));
    }
    Ok(())
}

pub(super) fn check_toml(app: &mut EshApp, existing: Option<&str>, theme: &str, append_item: &str) {
    app.err = verify_toml_merge(existing, theme, append_item).err();
}

fn verify_toml_merge(
    existing: Option<&str>,
    theme: &str,
    append_item: &str,
) -> Result<(), (String, String)> {
    let mut patch = Map::new();
    patch.insert("theme".to_owned(), json!(theme));
    patch.insert("imports".to_owned(), json!([append_item, append_item]));
    let append_arrays = vec!["imports".to_owned()];

    let once = apply_toml_merge(existing, &patch, &append_arrays)
        .map_err(|e| ("toml-merge-ok".to_owned(), format!("{e}")))?;
    let twice = apply_toml_merge(Some(&once), &patch, &append_arrays)
        .map_err(|e| ("toml-merge-second".to_owned(), format!("{e}")))?;
    if once != twice {
        return Err((
            "toml-merge-idempotent".to_owned(),
            format!("apply_toml_merge not idempotent:\n1={once:?}\n2={twice:?}"),
        ));
    }
    Ok(())
}

pub(super) fn check_managed_block(app: &mut EshApp, spec: &ManagedBlockSpec) {
    app.err = verify_managed_block(spec).err();
}

fn verify_managed_block(spec: &ManagedBlockSpec) -> Result<(), (String, String)> {
    let placement = if spec.top {
        ManagedBlockPlacement::Top
    } else {
        ManagedBlockPlacement::Bottom
    };
    let once = apply_managed_block(
        &spec.existing,
        &spec.marker,
        &spec.comment,
        &spec.content,
        placement,
    )
    .map_err(|e| ("managed-block-apply".to_owned(), format!("{e}")))?;
    let twice = apply_managed_block(&once, &spec.marker, &spec.comment, &spec.content, placement)
        .map_err(|e| ("managed-block-reapply".to_owned(), format!("{e}")))?;
    if once != twice {
        return Err((
            "managed-block-idempotent".to_owned(),
            format!("apply_managed_block not idempotent:\n1={once:?}\n2={twice:?}"),
        ));
    }
    verify_strip_roundtrip(&once, spec)
}

fn verify_strip_roundtrip(applied: &str, spec: &ManagedBlockSpec) -> Result<(), (String, String)> {
    let stripped = strip_managed_block(applied, &spec.marker, &spec.comment)
        .map_err(|e| ("managed-block-strip".to_owned(), format!("{e}")))?;
    let stripped_twice = strip_managed_block(&stripped, &spec.marker, &spec.comment)
        .map_err(|e| ("managed-block-strip-twice".to_owned(), format!("{e}")))?;
    if stripped != stripped_twice {
        return Err((
            "managed-block-strip-idempotent".to_owned(),
            "strip_managed_block not idempotent".to_owned(),
        ));
    }
    if stripped != spec.existing {
        return Err((
            "managed-block-roundtrip".to_owned(),
            format!(
                "strip(apply(orig)) != orig:\n orig={:?}\n got={stripped:?}",
                spec.existing
            ),
        ));
    }
    Ok(())
}

pub(super) fn check_malformed_block(app: &mut EshApp, which: u8) {
    let broken = match which % 4 {
        0 => "# BEGIN KYLVER SYNC test\nfoo = 1\n",
        1 => "foo = 1\n# END KYLVER SYNC test\n",
        2 => "# END KYLVER SYNC test\n# BEGIN KYLVER SYNC test\n",
        _ => "# BEGIN KYLVER SYNC test\n# BEGIN KYLVER SYNC test\n# END KYLVER SYNC test\n",
    };
    if apply_managed_block(broken, "test", "#", "x = 1", ManagedBlockPlacement::Bottom).is_ok()
        || strip_managed_block(broken, "test", "#").is_ok()
    {
        app.err = Some((
            "malformed-block-rejected".to_owned(),
            format!("malformed managed block was accepted: {broken:?}"),
        ));
    }
}

pub(super) fn check_ledger(app: &mut EshApp, target_id: String, pending_global: bool) {
    app.ledger.pending_global = pending_global;
    app.ledger
        .targets
        .insert(target_id, TargetLedgerEntry::default());
    if let Err(e) = app.ledger.save_to_path(&app.ledger_path) {
        app.err = Some(("ledger-save".to_owned(), format!("{e}")));
        return;
    }
    match SyncLedger::load_from_path(&app.ledger_path) {
        Ok(reloaded) if reloaded == app.ledger => {}
        Ok(reloaded) => {
            app.err = Some((
                "ledger-roundtrip".to_owned(),
                format!("reloaded ledger != saved:\n{reloaded:?}\n{:?}", app.ledger),
            ));
        }
        Err(e) => app.err = Some(("ledger-load".to_owned(), format!("{e}"))),
    }
}

pub(super) fn check_backup_and_sandbox(app: &mut EshApp, spec: &SandboxSpec) {
    let Some(home) = app.xdg.home.as_deref() else {
        return;
    };
    app.err = verify_backup(&app.backups_dir, home, &spec.target_id)
        .and_then(|()| verify_sandbox_rules(home, &app.xdg, spec))
        .err();
}

fn is_unsafe_dir_name(name: &str) -> bool {
    name.is_empty() || name == "." || name == ".." || name.contains('/')
}

fn verify_backup(backups_dir: &Path, home: &Path, target_id: &str) -> Result<(), (String, String)> {
    let clean_dir = sanitize_target_dir_name(target_id);
    if is_unsafe_dir_name(&clean_dir) {
        return Err((
            "sanitize-target-dir".to_owned(),
            format!("unsafe target dir name: {clean_dir:?}"),
        ));
    }
    let safe_file = home.join(".config/myapp/settings.conf");
    let backup = create_first_touch_backup(backups_dir, target_id, &safe_file)
        .map_err(|e| ("backup-create".to_owned(), format!("{e}")))?;
    if !backup.starts_with(backups_dir) {
        return Err((
            "backup-contained".to_owned(),
            format!("backup {} escaped backups_dir", backup.display()),
        ));
    }
    if fs::read(&backup).ok() != fs::read(&safe_file).ok() {
        return Err((
            "backup-preserves-bytes".to_owned(),
            "first-touch backup bytes did not match original".to_owned(),
        ));
    }
    Ok(())
}

fn verify_sandbox_rules(
    home: &Path,
    xdg: &XdgEnv,
    spec: &SandboxSpec,
) -> Result<(), (String, String)> {
    let safe_file = home.join(".config/myapp/settings.conf");
    if verify_safe_write_target(&safe_file, xdg, false).is_err() {
        return Err((
            "sandbox-allows-safe-target".to_owned(),
            "safe target inside $XDG_CONFIG_HOME/myapp was rejected".to_owned(),
        ));
    }
    if spec.symlink_escape {
        verify_symlink_escapes_rejected(home, &safe_file, xdg)?;
    }
    if spec.forbidden_target {
        verify_forbidden_paths_rejected(home, xdg)?;
    }
    Ok(())
}

fn verify_symlink_escapes_rejected(
    home: &Path,
    safe_file: &Path,
    xdg: &XdgEnv,
) -> Result<(), (String, String)> {
    let escaped_parent = home.join(".config/escape-dir/new.conf");
    let escaped_leaf = home.join(".config/myapp/escape-file.conf");
    let any_accepted = verify_safe_write_target(&escaped_parent, xdg, false).is_ok()
        || verify_safe_write_target(&escaped_leaf, xdg, false).is_ok()
        || resolve_safe_symlink_destination(safe_file, "../escape-dir/x", xdg).is_ok()
        || resolve_safe_symlink_destination(safe_file, "/etc/passwd", xdg).is_ok();
    if any_accepted {
        return Err((
            "sandbox-rejects-symlink-escape".to_owned(),
            "sandbox accepted symlink escape or traversal destination".to_owned(),
        ));
    }
    Ok(())
}

fn verify_forbidden_paths_rejected(home: &Path, xdg: &XdgEnv) -> Result<(), (String, String)> {
    let ssh_key = home.join(".ssh/config");
    let own_kylver = home.join(".config/kylver/shell.toml");
    if verify_safe_write_target(&ssh_key, xdg, false).is_ok()
        || verify_safe_write_target(&own_kylver, xdg, false).is_ok()
    {
        return Err((
            "sandbox-rejects-forbidden".to_owned(),
            "sandbox accepted forbidden sensitive or kylver-owned path".to_owned(),
        ));
    }
    Ok(())
}
