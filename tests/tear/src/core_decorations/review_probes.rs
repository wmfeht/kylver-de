// SPDX-License-Identifier: MIT

use std::fs;

use kylver_core::{
    ButtonSide, ChromeMode, ChromePatch, ChromeProvider, ChromeSpec, ColorRef,
    MAX_CHROME_HEIGHT_PX, MAX_COMPACT_INDICATOR_PX, MIN_CHROME_HEIGHT_PX, MIN_COMPACT_INDICATOR_PX,
    TabStripPatch, TabStyle, WindowDecorationContext,
};
use kylver_tokens::{Rgba, SemanticTokens};
use serde::{Deserialize, Serialize};

use super::DecoApp;
use super::sanitized::verify_spec_sanitized;

const RETIRED_PACK_IDS: [&str; 2] = ["kylver.neon", "kylver.minimal"];
const ROOT_OVERRIDE_ID: &str = "user.root_override";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RadiusKind {
    Normal,
    Large,
    Negative,
    AboveMax,
    Nan,
    PosInf,
    NegInf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TabStyleKind {
    Pills,
    Folders,
    Underline,
    Compact,
}

impl TabStyleKind {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Pills => "pills",
            Self::Folders => "folders",
            Self::Underline => "underline",
            Self::Compact => "compact",
        }
    }

    pub(super) const fn to_core(self) -> TabStyle {
        match self {
            Self::Pills => TabStyle::Pills,
            Self::Folders => TabStyle::Folders,
            Self::Underline => TabStyle::Underline,
            Self::Compact => TabStyle::Compact,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootOverrideSpec {
    pub base_height: i32,
    pub root_height: i32,
    pub base_tab_style: TabStyleKind,
    pub root_tab_style: TabStyleKind,
    pub compact_thickness: u32,
    pub active_bg_hex: String,
}

pub(super) fn probe_root_override(
    app: &mut DecoApp,
    spec: &RootOverrideSpec,
) -> Result<(), (String, String)> {
    let prev_active = app.registry.active_id().to_owned();
    let pack_dir = app.user_root.join("root_override");
    fs::create_dir_all(&pack_dir).map_err(|e| ("mkdir-root-override".to_owned(), e.to_string()))?;
    let manifest = format!(
        "id = \"{ROOT_OVERRIDE_ID}\"\nname = \"Root Override\"\nversion = \"0.1.0\"\nkind = \"decoration\"\nentry = \"decoration.luau\"\n"
    );
    fs::write(pack_dir.join("manifest.toml"), manifest)
        .map_err(|e| ("write-root-override-manifest".to_owned(), e.to_string()))?;
    let script = format!(
        "return {{\n\
            base = {{\n\
                titlebar = {{ height = {}, button_side = \"left\" }},\n\
                tab_strip = {{ height = 38, style = \"{}\", compact_indicator_thickness = 4, active_background = \"#010203\" }},\n\
            }},\n\
            titlebar = {{ height = {} }},\n\
            tab_strip = {{ style = \"{}\", compact_indicator_thickness = {}, active_background = \"{}\" }},\n\
        }}",
        spec.base_height,
        spec.base_tab_style.as_str(),
        spec.root_height,
        spec.root_tab_style.as_str(),
        spec.compact_thickness,
        spec.active_bg_hex,
    );
    fs::write(pack_dir.join("decoration.luau"), script)
        .map_err(|e| ("write-root-override-script".to_owned(), e.to_string()))?;

    let before_rev = app.registry.revision();
    app.registry.rescan_and_reload();
    if app.registry.revision() <= before_rev {
        return Err((
            "root-override-reload-rev".to_owned(),
            "rescan_and_reload did not bump revision".to_owned(),
        ));
    }
    app.last_reg_revision = app.registry.revision();

    let canonical = app
        .registry
        .set_active(ROOT_OVERRIDE_ID)
        .map_err(|e| ("root-override-activate".to_owned(), e.to_string()))?;
    let ctx = WindowDecorationContext {
        chrome_mode: ChromeMode::TabStrip,
        ..WindowDecorationContext::default()
    };
    let resolved = app.registry.resolve(&ctx);
    let _ = app.registry.set_active(&prev_active);

    if canonical != ROOT_OVERRIDE_ID {
        return Err((
            "root-override-id".to_owned(),
            format!("expected {ROOT_OVERRIDE_ID}, got {canonical}"),
        ));
    }
    verify_spec_sanitized(&resolved)?;
    verify_root_override_fields(&resolved, spec)
}

fn verify_root_override_fields(
    resolved: &ChromeSpec,
    spec: &RootOverrideSpec,
) -> Result<(), (String, String)> {
    let expected_h = (spec.root_height as f32).clamp(MIN_CHROME_HEIGHT_PX, MAX_CHROME_HEIGHT_PX);
    if resolved.titlebar.height != Some(expected_h) {
        return Err((
            "root-override-titlebar-height".to_owned(),
            format!(
                "expected root titlebar.height {expected_h}, got {:?}",
                resolved.titlebar.height
            ),
        ));
    }
    if resolved.titlebar.button_side != ButtonSide::Left {
        return Err((
            "root-override-keeps-base-button-side".to_owned(),
            format!(
                "expected base button_side=Left preserved, got {:?}",
                resolved.titlebar.button_side
            ),
        ));
    }
    if resolved.tab_strip.height != Some(38.0) {
        return Err((
            "root-override-keeps-base-tab-height".to_owned(),
            format!(
                "expected base tab_strip.height=38.0 preserved, got {:?}",
                resolved.tab_strip.height
            ),
        ));
    }
    if resolved.tab_strip.style != spec.root_tab_style.to_core() {
        return Err((
            "root-override-tab-style".to_owned(),
            format!(
                "expected root tab_strip.style {:?}, got {:?}",
                spec.root_tab_style.to_core(),
                resolved.tab_strip.style
            ),
        ));
    }
    let expected_thick = spec
        .compact_thickness
        .clamp(MIN_COMPACT_INDICATOR_PX, MAX_COMPACT_INDICATOR_PX);
    if resolved.tab_strip.compact_indicator_thickness != expected_thick {
        return Err((
            "root-override-compact-thickness".to_owned(),
            format!(
                "expected compact_indicator_thickness {expected_thick}, got {}",
                resolved.tab_strip.compact_indicator_thickness
            ),
        ));
    }
    let expected_bg = Rgba::from_hex(&spec.active_bg_hex)
        .map(ColorRef::Rgba)
        .map_err(|e| ("root-override-hex".to_owned(), e.to_string()))?
        .sanitized();
    if resolved.tab_strip.active_background.as_ref() != Some(&expected_bg) {
        return Err((
            "root-override-active-bg".to_owned(),
            format!(
                "expected active_background {expected_bg:?}, got {:?}",
                resolved.tab_strip.active_background
            ),
        ));
    }
    Ok(())
}

pub(super) fn probe_compact_and_active_bg(
    style: TabStyleKind,
    compact_thickness: u32,
) -> Result<(), (String, String)> {
    let color = ColorRef::rgba(Rgba::from_rgb8(0x11, 0x22, 0x33));
    let mut base = ChromeSpec::default();
    base.apply_patch(&ChromePatch {
        tab_strip: Some(TabStripPatch {
            style: Some(style.to_core()),
            compact_indicator_thickness: Some(compact_thickness),
            active_background: Some(color.clone()),
            ..TabStripPatch::default()
        }),
        ..ChromePatch::default()
    });
    let spec = base.sanitized();
    verify_spec_sanitized(&spec)?;
    let expected = compact_thickness.clamp(MIN_COMPACT_INDICATOR_PX, MAX_COMPACT_INDICATOR_PX);
    if spec.tab_strip.compact_indicator_thickness != expected {
        return Err((
            "compact-thickness-clamp".to_owned(),
            format!(
                "expected {expected}, got {}",
                spec.tab_strip.compact_indicator_thickness
            ),
        ));
    }
    if spec.tab_strip.active_background.as_ref() != Some(&color) {
        return Err((
            "active-bg-preserved".to_owned(),
            format!(
                "expected active_background {color:?} for {style:?}, got {:?}",
                spec.tab_strip.active_background
            ),
        ));
    }
    Ok(())
}

pub(super) fn probe_tokens_and_retired_packs(
    app: &mut DecoApp,
    kind: RadiusKind,
) -> Result<(), (String, String)> {
    let (raw, expected) = match kind {
        RadiusKind::Normal => (4.0, 8.0),
        RadiusKind::Large => (12.0, 24.0),
        RadiusKind::Negative => (-5.0, 0.0),
        RadiusKind::AboveMax => (50.0, 64.0),
        RadiusKind::Nan => (f32::NAN, 8.0),
        RadiusKind::PosInf => (f32::INFINITY, 8.0),
        RadiusKind::NegInf => (f32::NEG_INFINITY, 8.0),
    };
    let mut tokens = SemanticTokens::dark_default();
    tokens.base_radius = raw;
    let got = tokens.window_outer_base_radius();
    if (got - expected).abs() > 1e-4 {
        return Err((
            "window-outer-base-radius".to_owned(),
            format!("base_radius={raw} produced {got}, expected {expected}"),
        ));
    }

    let ids = app.registry.ordered_decoration_ids();
    for retired in RETIRED_PACK_IDS {
        if ids.iter().any(|id| id == retired) {
            return Err((
                "retired-pack-listed".to_owned(),
                format!("retired pack {retired} still in {ids:?}"),
            ));
        }
        let before = app.registry.active_id().to_owned();
        if app.registry.set_active(retired).is_ok() {
            let _ = app.registry.set_active(&before);
            return Err((
                "retired-pack-activatable".to_owned(),
                format!("retired pack {retired} unexpectedly activated"),
            ));
        }
        if app.registry.active_id() != before {
            return Err((
                "retired-pack-mutated-active".to_owned(),
                format!("failed switch to {retired} changed active_id from {before}"),
            ));
        }
    }
    Ok(())
}
