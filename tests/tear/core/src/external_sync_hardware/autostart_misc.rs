// SPDX-License-Identifier: MIT

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use kylver_core::hdr::synthesize_edid_icc_v4;
use kylver_services::autostart::{
    AutostartSource, NewAutostartSpec, create_autostart_entry_in, is_applicable_to_kylver,
    list_autostart_entries_in, remove_autostart_entry_in, set_autostart_enabled_in,
    validate_autostart_id,
};
use kylver_services::color_profile::{
    ColorProfileExportRequest, ColorProfileExportSource, default_export_filename,
    export_color_profile, validate_and_import_color_profile,
};
use kylver_services::file_chooser::{
    FileChooserDialog, FileChooserFilter, FileChooserFilterRule, OpenFileRequest, SaveFileRequest,
    build_open_file_options, build_save_file_options, decode_file_uri, parse_file_chooser_response,
};
use kylver_services::tray::{
    TrayStatus, argb32_to_rgba8888, format_sni_service_key, parse_sni_service_key,
};
use tear_host::Failure;
use zbus::zvariant::{OwnedValue, Value};

use super::EshApp;

pub(super) struct AutostartInput {
    pub op: u8,
    pub id: String,
    pub name: String,
    pub exec: String,
    pub enabled: bool,
}

pub(super) struct ColorProfileInput {
    pub corrupt: bool,
    pub symlink_escape: bool,
    pub hdr: bool,
}

pub(super) fn seed_autostart(user_dir: &Path, sys_dir: &Path) -> Result<(), Failure> {
    fs::create_dir_all(user_dir).map_err(|e| Failure::assert("mkdir-as-user", format!("{e}")))?;
    fs::create_dir_all(sys_dir).map_err(|e| Failure::assert("mkdir-as-sys", format!("{e}")))?;
    let sys_entry = "[Desktop Entry]\nType=Application\nName=System Tool\nExec=/usr/bin/true\n";
    fs::write(sys_dir.join("sys-tool.desktop"), sys_entry)
        .map_err(|e| Failure::assert("write-as-sys", format!("{e}")))?;
    Ok(())
}

pub(super) fn autostart_op(app: &mut EshApp, input: &AutostartInput) {
    let sys_dirs = vec![app.sys_autostart.clone()];
    app.err = match input.op % 4 {
        0 => verify_autostart_id_and_filter(&input.id),
        1 => verify_autostart_create(&app.user_autostart, &input.name, &input.exec),
        2 => verify_autostart_toggle(&app.user_autostart, &sys_dirs, &input.id, input.enabled),
        _ => verify_autostart_remove_and_list(&app.user_autostart, &sys_dirs, &input.id),
    }
    .err();
}

fn is_bad_autostart_id(id: &str) -> bool {
    let bad_shape = id.is_empty() || id.trim() != id || id.starts_with('.');
    let bad_chars =
        id.contains("..") || id.contains(['/', '\\', '\0']) || id.chars().any(char::is_control);
    let has_suffix = id.to_ascii_lowercase().ends_with(".desktop");
    bad_shape || bad_chars || has_suffix
}

fn verify_autostart_id_and_filter(id: &str) -> Result<(), (String, String)> {
    let bad = is_bad_autostart_id(id);
    if validate_autostart_id(id).is_ok() == bad {
        return Err((
            "autostart-validate-id".to_owned(),
            format!(
                "validate_autostart_id({id:?}) disagreed with expected {}",
                !bad
            ),
        ));
    }
    let filter_ok = !is_applicable_to_kylver(&["GNOME".to_owned()], &[])
        && !is_applicable_to_kylver(&["Kylver".to_owned()], &["Kylver".to_owned()])
        && is_applicable_to_kylver(&["Kylver".to_owned()], &["GNOME".to_owned()]);
    if !filter_ok {
        return Err((
            "autostart-applicable-kylver".to_owned(),
            "is_applicable_to_kylver filter logic failed".to_owned(),
        ));
    }
    Ok(())
}

fn verify_autostart_create(
    user_dir: &Path,
    name: &str,
    exec: &str,
) -> Result<(), (String, String)> {
    let spec = NewAutostartSpec {
        name: name.to_owned(),
        exec: exec.to_owned(),
        comment: "Test".to_owned(),
        icon: "app".to_owned(),
        terminal: false,
    };
    let res = create_autostart_entry_in(user_dir, &spec);
    let expect_ok = !name.trim().is_empty()
        && !exec.trim().is_empty()
        && !name.contains('\n')
        && !exec.contains('\n');
    if res.is_ok() != expect_ok {
        return Err((
            "autostart-create".to_owned(),
            format!("create({name:?}, {exec:?}) = {res:?}, expect_ok={expect_ok}"),
        ));
    }
    Ok(())
}

fn verify_autostart_toggle(
    user_dir: &Path,
    sys_dirs: &[PathBuf],
    id: &str,
    enabled: bool,
) -> Result<(), (String, String)> {
    let Ok(entry) = set_autostart_enabled_in(user_dir, sys_dirs, id, enabled) else {
        return Ok(());
    };
    if entry.enabled != enabled {
        return Err((
            "autostart-toggle-sticks".to_owned(),
            format!(
                "set_autostart_enabled({id:?}, {enabled}) returned {}",
                entry.enabled
            ),
        ));
    }
    let restored_sys = id != "sys-tool" || !enabled || entry.source == AutostartSource::System;
    if !restored_sys {
        return Err((
            "autostart-shadow-restored".to_owned(),
            "re-enabling toggle-only system shadow did not restore System source".to_owned(),
        ));
    }
    Ok(())
}

fn verify_autostart_remove_and_list(
    user_dir: &Path,
    sys_dirs: &[PathBuf],
    id: &str,
) -> Result<(), (String, String)> {
    let had_user_file = user_dir.join(format!("{id}.desktop")).exists();
    let res = remove_autostart_entry_in(user_dir, sys_dirs, id);
    let deleted_system = id == "sys-tool" && !had_user_file && res.is_ok();
    if deleted_system {
        return Err((
            "autostart-refuses-delete-system".to_owned(),
            "remove_autostart_entry_in allowed deleting system-only entry".to_owned(),
        ));
    }
    let mut ids = BTreeSet::new();
    for item in list_autostart_entries_in(user_dir, sys_dirs) {
        if !ids.insert(item.id.clone()) {
            return Err((
                "autostart-list-unique".to_owned(),
                format!("duplicate autostart entry {}", item.id),
            ));
        }
    }
    Ok(())
}

pub(super) fn check_chooser_and_tray(app: &mut EshApp, uri: &str, code: u32, sni_key: &str) {
    app.err = verify_file_chooser(uri, code)
        .and_then(|()| verify_tray(sni_key))
        .err();
}

fn verify_file_chooser(uri: &str, code: u32) -> Result<(), (String, String)> {
    let dialog = FileChooserDialog::new(
        "tok-1",
        "Select File",
        "Open",
        vec![FileChooserFilter::new(
            "All",
            vec![FileChooserFilterRule::glob("*.icc")],
        )],
    );
    let open_req = OpenFileRequest::single(dialog.clone());
    let save_req = SaveFileRequest::new(dialog, "out.icc");
    let open_opts = build_open_file_options(&open_req);
    let save_opts = build_save_file_options(&save_req);
    if !open_opts.contains_key("multiple") || !save_opts.contains_key("current_name") {
        return Err((
            "file-chooser-options".to_owned(),
            "missing expected portal option keys".to_owned(),
        ));
    }
    let decoded = decode_file_uri(uri);
    if uri.contains("%00") && decoded.is_some() {
        return Err((
            "file-uri-nul-rejected".to_owned(),
            format!("decode_file_uri accepted NUL byte in {uri:?}"),
        ));
    }
    verify_portal_response(uri, code, decoded)
}

fn verify_portal_response(
    uri: &str,
    code: u32,
    decoded: Option<PathBuf>,
) -> Result<(), (String, String)> {
    let mut results = HashMap::new();
    if let Ok(v) = OwnedValue::try_from(Value::from(vec![uri.to_owned()])) {
        results.insert("uris".to_owned(), v);
    }
    let parsed = parse_file_chooser_response(code, results);
    match code {
        1 | 2 if parsed != Ok(None) => Err((
            "file-chooser-cancel-none".to_owned(),
            format!("code {code} did not return Ok(None): {parsed:?}"),
        )),
        0 if decoded.is_some() && parsed != Ok(decoded) => Err((
            "file-chooser-ok-uri".to_owned(),
            format!("code 0 response mismatch: {parsed:?}"),
        )),
        c if c > 2 && parsed.is_ok() => Err((
            "file-chooser-unknown-code-err".to_owned(),
            format!("unknown code {c} unexpectedly succeeded"),
        )),
        _ => Ok(()),
    }
}

fn verify_tray(sni_key: &str) -> Result<(), (String, String)> {
    if let Some((bus, path)) = parse_sni_service_key(sni_key, Some(":1.42")) {
        let formatted = format_sni_service_key(&bus, &path);
        if !formatted.starts_with(&bus) {
            return Err((
                "tray-sni-format".to_owned(),
                format!("formatted key {formatted:?} lost bus {bus:?}"),
            ));
        }
    }
    let _ = TrayStatus::parse("NeedsAttention");
    let rgba = argb32_to_rgba8888(&[0xFF, 0x11, 0x22, 0x33]);
    if rgba != vec![0x11, 0x22, 0x33, 0xFF] {
        return Err((
            "tray-argb-to-rgba".to_owned(),
            format!("unexpected ARGB->RGBA conversion: {rgba:?}"),
        ));
    }
    Ok(())
}

pub(super) fn check_color_profile(app: &mut EshApp, input: ColorProfileInput) {
    app.err = verify_color_profile(app, input).err();
}

fn verify_color_profile(app: &EshApp, input: ColorProfileInput) -> Result<(), (String, String)> {
    let fname = default_export_filename("DP-1", input.hdr, None);
    let expected_suffix = if input.hdr { "-hdr.icc" } else { "-sdr.icc" };
    if !fname.ends_with(expected_suffix) {
        return Err((
            "color-profile-default-name".to_owned(),
            format!("unexpected filename {fname:?}"),
        ));
    }
    let src_dir = app._tmp.path().join("icc-src");
    let _ = fs::create_dir_all(&src_dir);
    let _ = fs::create_dir_all(&app.profiles_dir);
    if input.corrupt {
        return verify_corrupt_profile(&src_dir, &app.profiles_dir);
    }
    let valid_bytes = synthesize_edid_icc_v4("Tear Monitor", None, input.hdr)
        .map_err(|e| ("color-profile-synth".to_owned(), format!("{e}")))?;
    if input.symlink_escape {
        return verify_escape_export(app, &src_dir, &valid_bytes, input.hdr);
    }
    verify_valid_import(&src_dir, &app.profiles_dir, &valid_bytes)
}

fn verify_corrupt_profile(src_dir: &Path, profiles_dir: &Path) -> Result<(), (String, String)> {
    let bad = src_dir.join("bad.icc");
    let _ = fs::write(&bad, b"not-an-icc-profile");
    if validate_and_import_color_profile(&bad, profiles_dir, Some("DP-1")).is_ok() {
        return Err((
            "color-profile-corrupt-rejected".to_owned(),
            "corrupt ICC profile was accepted".to_owned(),
        ));
    }
    Ok(())
}

fn verify_escape_export(
    app: &EshApp,
    src_dir: &Path,
    valid_bytes: &[u8],
    hdr: bool,
) -> Result<(), (String, String)> {
    let secret = src_dir.join("outside.icc");
    let _ = fs::write(&secret, valid_bytes);
    let escape = app.profiles_dir.join("escape.icc");
    let _ = fs::remove_file(&escape);
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(&secret, &escape);

    let dest = app._tmp.path().join("exported-fallback.icc");
    let res = export_color_profile(&ColorProfileExportRequest {
        output_name: "DP-1",
        hdr_enabled: hdr,
        active_spec: Some("profiles/escape.icc"),
        profiles_dir: Some(&app.profiles_dir),
        edid_description: "Fallback EDID",
        edid_primaries_xy: None,
        dest_path: &dest,
    });
    match res {
        Ok(ColorProfileExportSource::SynthesizedEdidIccV4) => Ok(()),
        other => Err((
            "color-profile-escape-fallback".to_owned(),
            format!("expected SynthesizedEdidIccV4 on symlink escape, got {other:?}"),
        )),
    }
}

fn verify_valid_import(
    src_dir: &Path,
    profiles_dir: &Path,
    valid_bytes: &[u8],
) -> Result<(), (String, String)> {
    let src = src_dir.join("valid.icc");
    let _ = fs::write(&src, valid_bytes);
    let imported = validate_and_import_color_profile(&src, profiles_dir, Some("DP-1"))
        .map_err(|e| ("color-profile-import-ok".to_owned(), e))?;
    if !imported.dest_path.starts_with(profiles_dir) {
        return Err((
            "color-profile-contained".to_owned(),
            "imported profile escaped profiles_dir".to_owned(),
        ));
    }
    Ok(())
}
