// SPDX-License-Identifier: MIT

use std::{collections::HashMap, path::PathBuf};

use kylver_portal::{
    PortalSettingValue, PortalSettings, PortalSettingsBackend,
    picker_client::{
        MAX_PICKER_REQUEST_ID_BYTES, PickerDecision, PortalCandidate, PortalPickerOptions,
        ThumbnailDirGuard, bound_picker_request_id, build_candidates_from_catalog,
        sanitize_request_id_for_path, validate_picker_response,
    },
    settings::{
        ACCENT_COLOR_KEY, APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY, CONTRAST_KEY,
        namespace_matches_any,
    },
    wayland_capture::{CaptureCatalog, OutputCatalogEntry, ToplevelCatalogEntry},
};
use wayland_client::protocol::wl_output;

use super::actions::{PickerStepSpec, SettingsSpec};

pub struct PickerSettingsOps {
    thumb_root: PathBuf,
    settings_backend: PortalSettingsBackend,
    catalog: CaptureCatalog,
    seq: u64,
}

impl PickerSettingsOps {
    pub fn new(thumb_root: PathBuf) -> Self {
        let mut catalog = CaptureCatalog::new();
        catalog.upsert_output(OutputCatalogEntry {
            global_id: 10,
            connector_name: "DP-1".to_owned(),
            description: "Primary".to_owned(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 1920,
            logical_height: 1080,
            mode_width: 1920,
            mode_height: 1080,
            refresh_mhz: 144_000,
            scale: 1,
            transform: wl_output::Transform::Normal,
            wl_output: None,
        });
        catalog.upsert_toplevel(ToplevelCatalogEntry {
            identifier: "win-1".to_owned(),
            app_id: "org.kylver.app0".to_owned(),
            title: "Editor".to_owned(),
            handle: None,
        });
        Self {
            thumb_root,
            settings_backend: PortalSettingsBackend::new(PortalSettings::default()),
            catalog,
            seq: 1,
        }
    }

    pub fn catalog(&self) -> &CaptureCatalog {
        &self.catalog
    }

    pub fn picker_step(&mut self, spec: PickerStepSpec) -> Result<(), (String, String)> {
        self.seq += 1;
        let offered =
            build_candidates_from_catalog(&self.catalog, spec.allow_monitors, spec.allow_windows);
        let portal_cands: Vec<_> = offered.iter().map(|o| o.candidate.clone()).collect();
        let opts = PortalPickerOptions {
            allow_monitors: spec.allow_monitors,
            allow_windows: spec.allow_windows,
            multiple: false,
            allow_persist: true,
            cursor_mode: 1,
        };
        verify_picker_validation(&opts, &portal_cands, spec.bad_selection)?;
        let bounded = verify_picker_request_id(self.seq)?;
        verify_thumbnail_dir_lifecycle(&self.thumb_root, &bounded)
    }

    pub fn update_settings(&mut self, spec: SettingsSpec) -> Result<(), (String, String)> {
        let accent = accent_for_variant(spec.accent_variant);
        let next = PortalSettings::from_raw(spec.color_scheme, accent, spec.contrast);
        verify_settings_sanitized(&next)?;

        let prev = self.settings_backend.snapshot();
        let changes = self.settings_backend.update(next.clone());
        let after = self.settings_backend.snapshot();
        verify_settings_diff(&prev, &after, &next, &changes)?;
        verify_settings_lookup_contract(&after)
    }
}

fn verify_picker_validation(
    opts: &PortalPickerOptions,
    portal_cands: &[PortalCandidate],
    bad_selection: bool,
) -> Result<(), (String, String)> {
    if bad_selection {
        let res = validate_picker_response(
            true,
            r#"["window:win-1","monitor:DP-1"]"#,
            true,
            opts,
            portal_cands,
        );
        if res.is_ok() {
            return Err((
                "picker-bad-selection-accepted".to_owned(),
                "validate_picker_response accepted multiple/disallowed IDs".to_owned(),
            ));
        }
        return Ok(());
    }
    let Some(first) = portal_cands.first() else {
        return Ok(());
    };
    let json =
        serde_json::to_string(&vec![&first.id]).map_err(|e| ("json".to_owned(), e.to_string()))?;
    let decision = validate_picker_response(true, &json, true, opts, portal_cands)
        .map_err(|e| ("picker-valid-rejected".to_owned(), e.to_string()))?;
    if !matches!(decision, PickerDecision::Selected { persist: true, .. }) {
        return Err((
            "picker-decision-mismatch".to_owned(),
            format!("unexpected picker decision: {decision:?}"),
        ));
    }
    Ok(())
}

fn verify_picker_request_id(seq: u64) -> Result<String, (String, String)> {
    let long_req = format!(
        "/org/freedesktop/portal/desktop/request/{}/{seq}",
        "a".repeat(300)
    );
    let bounded = bound_picker_request_id(&long_req);
    let valid_bound = bounded.len() <= MAX_PICKER_REQUEST_ID_BYTES
        && bounded == bound_picker_request_id(&long_req);
    if !valid_bound {
        return Err((
            "bound-picker-id".to_owned(),
            format!(
                "bounded id len={} violated length/determinism",
                bounded.len()
            ),
        ));
    }
    let sanitized = sanitize_request_id_for_path("../../etc/passwd\x00");
    let safe_path = !sanitized.is_empty() && !sanitized.contains('/') && !sanitized.contains('.');
    if !safe_path {
        return Err((
            "sanitize-request-id".to_owned(),
            format!("unsanitized path characters remained: {sanitized}"),
        ));
    }
    Ok(bounded)
}

fn verify_thumbnail_dir_lifecycle(
    thumb_root: &std::path::Path,
    req_id: &str,
) -> Result<(), (String, String)> {
    let dir_path = {
        let guard = ThumbnailDirGuard::create_in(thumb_root, req_id)
            .map_err(|e| ("thumb-dir-create".to_owned(), e.to_string()))?;
        let thumb = guard
            .write_thumbnail_png(0, b"\x89PNG\r\n\x1a\n")
            .map_err(|e| ("thumb-write".to_owned(), e.to_string()))?;
        if !thumb.exists() {
            return Err((
                "thumb-missing".to_owned(),
                "written thumbnail file does not exist".to_owned(),
            ));
        }
        guard.dir().to_path_buf()
    };
    if dir_path.exists() {
        return Err((
            "thumb-dir-not-cleaned".to_owned(),
            format!(
                "ThumbnailDirGuard drop did not remove {}",
                dir_path.display()
            ),
        ));
    }
    Ok(())
}

fn accent_for_variant(variant: u8) -> (f64, f64, f64) {
    match variant % 4 {
        0 => (0.2, 0.4, 0.8),
        1 => (1.5, -0.2, 0.5),
        2 => (f64::NAN, f64::INFINITY, -0.0),
        _ => (0.9, 0.1, 0.3),
    }
}

fn verify_settings_sanitized(settings: &PortalSettings) -> Result<(), (String, String)> {
    let (r, g, b) = settings.accent_color();
    let valid = [r, g, b].iter().all(|c| (0.0..=1.0).contains(c))
        && settings.color_scheme() <= 2
        && settings.contrast() <= 1;
    if !valid {
        return Err((
            "settings-unsanitized".to_owned(),
            format!("PortalSettings::from_raw left out-of-range value: {settings:?}"),
        ));
    }
    Ok(())
}

fn verify_settings_diff(
    prev: &PortalSettings,
    after: &PortalSettings,
    expected: &PortalSettings,
    changes: &[kylver_portal::PortalSettingChange],
) -> Result<(), (String, String)> {
    if after != expected {
        return Err((
            "settings-backend-mismatch".to_owned(),
            "PortalSettingsBackend snapshot does not match updated value".to_owned(),
        ));
    }
    if !after.diff(after).is_empty() {
        return Err((
            "settings-self-diff-nonempty".to_owned(),
            "PortalSettings::diff(x, x) was non-empty".to_owned(),
        ));
    }
    if prev == after && !changes.is_empty() {
        return Err((
            "settings-spurious-diff".to_owned(),
            format!("identical settings produced changes: {changes:?}"),
        ));
    }
    for ch in changes {
        if after.get(ch.namespace, ch.key).as_ref() != Some(&ch.value) {
            return Err((
                "settings-diff-get-mismatch".to_owned(),
                format!("diff reported {ch:?} mismatched get()"),
            ));
        }
    }
    Ok(())
}

fn verify_settings_lookup_contract(settings: &PortalSettings) -> Result<(), (String, String)> {
    let all = settings.read_all(&["org.freedesktop.*".to_owned()]);
    if all.get(APPEARANCE_NAMESPACE).map(HashMap::len) != Some(3) {
        return Err((
            "settings-read-all-wildcard".to_owned(),
            "read_all(org.freedesktop.*) did not return 3 appearance keys".to_owned(),
        ));
    }
    let keys_ok = settings.get(APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY)
        == Some(PortalSettingValue::U32(settings.color_scheme()))
        && settings.get(APPEARANCE_NAMESPACE, CONTRAST_KEY)
            == Some(PortalSettingValue::U32(settings.contrast()))
        && settings
            .get(APPEARANCE_NAMESPACE, ACCENT_COLOR_KEY)
            .is_some();
    let ns_ok = settings.read("org.other", "missing").is_err()
        && namespace_matches_any(APPEARANCE_NAMESPACE, &[])
        && !namespace_matches_any(APPEARANCE_NAMESPACE, &["org.gnome.*".to_owned()]);
    if !keys_ok || !ns_ok {
        return Err((
            "settings-contract-violation".to_owned(),
            "PortalSettings lookup/namespace contract failed".to_owned(),
        ));
    }
    Ok(())
}
