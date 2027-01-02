// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use kylver_core::Rect;
use kylver_luau::desktop::{HitRect, InteractiveKind};
use kylver_shell_core::desktop_widgets::{
    ExportImportError, WidgetInputContext, apply_import, compute_plane_input_region,
    compute_widget_hit_rects, parse_and_validate_config, preview_import, sanitize_for_export,
    to_protocol_input_region,
};

use super::{CheckResult, DesktopWidgetsEditorAction, ensure, make_widget};

pub(super) fn apply(action: DesktopWidgetsEditorAction) -> CheckResult {
    match action {
        DesktopWidgetsEditorAction::InputRegionMatrix => check_input_region_matrix(),
        DesktopWidgetsEditorAction::InputRegionLetterboxAndDisabled => {
            check_letterbox_and_disabled()
        }
        DesktopWidgetsEditorAction::ExportSanitizationMatrix => check_export_sanitization(),
        DesktopWidgetsEditorAction::ImportPreviewAndConfirmMatrix => {
            check_import_preview_and_confirm()
        }
        _ => Ok(()),
    }
}

fn sample_hit(key: &str, box_rect: [f32; 4], disabled: bool) -> HitRect {
    HitRect {
        key: key.to_owned(),
        kind: InteractiveKind::Button,
        box_rect,
        disabled,
        on_activate: None,
        on_change: None,
    }
}

fn base_ctx() -> WidgetInputContext {
    WidgetInputContext {
        bounds: Rect::new(100.0, 100.0, 200.0, 200.0),
        scene_size: (200.0, 200.0),
        opacity: 1.0,
        interactive: true,
        visible: true,
        locked: false,
        editing: false,
        fading_out: false,
    }
}

fn blocked_input_contexts(base: WidgetInputContext) -> [(&'static str, WidgetInputContext); 7] {
    [
        (
            "non-interactive",
            WidgetInputContext {
                interactive: false,
                ..base
            },
        ),
        (
            "hidden",
            WidgetInputContext {
                visible: false,
                ..base
            },
        ),
        (
            "locked",
            WidgetInputContext {
                locked: true,
                ..base
            },
        ),
        (
            "editing",
            WidgetInputContext {
                editing: true,
                ..base
            },
        ),
        (
            "fading-out",
            WidgetInputContext {
                fading_out: true,
                ..base
            },
        ),
        (
            "zero-opacity",
            WidgetInputContext {
                opacity: 0.0,
                ..base
            },
        ),
        (
            "nan-opacity",
            WidgetInputContext {
                opacity: f32::NAN,
                ..base
            },
        ),
    ]
}

fn check_input_region_matrix() -> CheckResult {
    let hits = vec![sample_hit("btn", [10.0, 20.0, 80.0, 40.0], false)];
    let base = base_ctx();
    let active = compute_plane_input_region(&[(base, &hits)]);
    ensure(
        to_protocol_input_region(&active) == vec![(110, 120, 80, 40)],
        "input-region-active",
        "active hit rect did not map to expected protocol rect",
    )?;
    for (label, ctx) in blocked_input_contexts(base) {
        let rects = compute_widget_hit_rects(ctx, &hits);
        let proto = to_protocol_input_region(&rects);
        ensure(
            rects.is_empty() && proto.is_empty(),
            "input-region-click-through",
            format!("{label}: expected empty Vec, got {proto:?}"),
        )?;
    }
    Ok(())
}

fn check_letterbox_and_disabled() -> CheckResult {
    let ctx = WidgetInputContext {
        bounds: Rect::new(0.0, 0.0, 400.0, 200.0),
        scene_size: (200.0, 200.0),
        ..base_ctx()
    };
    let hits = vec![
        sample_hit("ok", [-50.0, 10.0, 100.0, 40.0], false),
        sample_hit("off", [10.0, 10.0, 50.0, 50.0], true),
        sample_hit("bad-nan", [f32::NAN, 0.0, 10.0, 10.0], false),
    ];
    let proto = to_protocol_input_region(&compute_widget_hit_rects(ctx, &hits));
    ensure(
        proto == vec![(100, 10, 50, 40)],
        "input-region-letterbox-clip",
        format!("expected clipped letterbox rect [(100, 10, 50, 40)], got {proto:?}"),
    )
}

fn check_export_sanitization() -> CheckResult {
    let raw_toml = r#"
version = 1
enabled = true

[[widgets]]
id = "tide-1"
plugin = "local.tide"
output = "DP-1-serial-999"
workspace = "2"
anchor = "center"
offset = [10.0, 20.0]
size = [300.0, 300.0]
z = 5
opacity = 0.8
interactive = true
enabled = true
private = true

[widgets.settings]
intensity = 0.75
output_id = "DP-1-secret"
permissions = ["process.run"]
grants = ["uptime"]
live_data = "cpu=44%"
model = "transient"
cached_assets = ["a.png"]
cache_dir = "/tmp/cache"
asset_path = "/home/u/.cache/x.png"
home_path = "~/Pictures/bg.png"
nested = { file = "/etc/passwd" }
paths = ["~/foo"]
"#;
    let cfg = parse_and_validate_config(raw_toml)
        .map_err(|e| ("parse-toml".to_owned(), e.to_string()))?;
    let exported = sanitize_for_export(&cfg.widgets[0]);
    let json =
        serde_json::to_string(&exported).map_err(|e| ("export-json".to_owned(), e.to_string()))?;
    for forbidden in [
        "DP-1-serial-999",
        "output_id",
        "permissions",
        "grants",
        "live_data",
        "transient",
        "cached_assets",
        "/tmp/cache",
        "/home/u",
        "~/Pictures",
        "/etc/passwd",
        "~/foo",
        "private",
    ] {
        ensure(
            !json.contains(forbidden),
            "export-strips-sensitive",
            format!("export leaked forbidden token {forbidden:?}: {json}"),
        )?;
    }
    ensure(
        exported.settings.contains_key("intensity") && exported.settings.len() == 1,
        "export-keeps-safe-setting",
        format!("unexpected retained settings: {:?}", exported.settings),
    )
}

fn check_import_preview_and_confirm() -> CheckResult {
    let w = make_widget("tide-1", "local.tide", "DP-1");
    let export = sanitize_for_export(&w);
    let mut existing = BTreeSet::new();
    existing.insert("tide-1".to_owned());

    let preview = preview_import(&export, &existing)
        .map_err(|e| ("import-preview".to_owned(), e.to_string()))?;
    ensure(
        preview.replaces_existing_id,
        "import-preview-detects-replace",
        "preview did not flag existing id replacement",
    )?;
    ensure(
        matches!(
            apply_import(&export, "HDMI-1", &existing, false),
            Err(ExportImportError::ConfirmationRequired(_))
        ),
        "import-requires-confirm",
        "apply_import replaced existing id without confirmation",
    )?;
    let applied = apply_import(&export, "HDMI-1", &existing, true)
        .map_err(|e| ("import-apply".to_owned(), e.to_string()))?;
    ensure(
        applied.output == "HDMI-1" && !applied.private && applied.settings.is_empty(),
        "import-apply-clean",
        format!("unexpected imported placement: {applied:?}"),
    )?;

    let mut bad_ver = export.clone();
    bad_ver.version = 99;
    ensure(
        matches!(
            preview_import(&bad_ver, &BTreeSet::new()),
            Err(ExportImportError::UnsupportedVersion(99))
        ),
        "import-rejects-bad-version",
        "preview accepted unsupported export version",
    )?;

    let mut bad_geom = export;
    bad_geom.opacity = f32::NAN;
    ensure(
        matches!(
            preview_import(&bad_geom, &BTreeSet::new()),
            Err(ExportImportError::InvalidGeometry(_))
        ),
        "import-rejects-nan-opacity",
        "preview accepted NaN opacity",
    )
}
