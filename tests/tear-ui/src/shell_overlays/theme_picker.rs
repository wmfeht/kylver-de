// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_kit::look::KylverLook;
use kylver_services::{ThemeCatalogEntry, ThemeOwnership, ThemePaletteSummary};
use kylver_shell_core::SurfaceContext;
use kylver_shell_ui::{
    THEME_PICKER_MODAL_ID, ThemePickerAction, ThemePickerOverlay, composite_srgb_over,
    linear_contrast_ratio,
};
use rune::render::Instance;
use rune::{Cx, El, ElementInfo, Env, Runtime};
use tear_host::Failure;

use super::{OverlayAction, OverlayApp};

#[derive(Clone, Debug)]
pub struct ThemeViewport {
    pub width: f32,
    pub height: f32,
    pub font_scale: f32,
    pub preset_idx: usize,
    pub roundness: Option<f32>,
}

impl Default for ThemeViewport {
    fn default() -> Self {
        Self {
            width: 1440.0,
            height: 900.0,
            font_scale: 1.0,
            preset_idx: 0,
            roundness: None,
        }
    }
}

pub(super) fn sample_catalog() -> Vec<ThemeCatalogEntry> {
    let palette = ThemePaletteSummary {
        background: "#1c2028".to_owned(),
        dark_background: "#141820".to_owned(),
        darker_background: "#10131a".to_owned(),
        lighter_background: "#262c36".to_owned(),
        foreground: "#e6edf3".to_owned(),
        accent: "#58a6ff".to_owned(),
        selection: "#30363d".to_owned(),
        muted: "#8b949e".to_owned(),
        red: "#f85149".to_owned(),
        orange: "#d29922".to_owned(),
        yellow: "#e3b341".to_owned(),
        green: "#3fb950".to_owned(),
        cyan: "#39c5cf".to_owned(),
        blue: "#58a6ff".to_owned(),
        magenta: "#bc8cff".to_owned(),
    };
    [
        ("kylver", "Kylver", false, true),
        ("kylver-light", "Kylver Light", true, false),
        ("kylver-dark", "Kylver Dark", false, false),
    ]
    .into_iter()
    .map(|(slug, name, is_light, is_active)| ThemeCatalogEntry {
        slug: slug.to_owned(),
        name: name.to_owned(),
        dir: format!("/themes/{slug}"),
        is_user: false,
        is_stock: true,
        ownership: ThemeOwnership::Stock,
        origin_stock: None,
        cloned_from: None,
        deletable: false,
        is_active,
        is_light,
        preview_path: None,
        preview_file_size: None,
        thumbnail_path: None,
        background_count: 1,
        palette: palette.clone(),
    })
    .collect()
}

fn pill_max_width_bound(output_size: (f32, f32)) -> f32 {
    let mon_w = if output_size.0.is_finite() && output_size.0 > 0.0 {
        output_size.0
    } else {
        1920.0
    };
    let (pad_h, nav_btn_w, nav_gap) = if mon_w < 680.0 {
        (10.0, 28.0, 6.0)
    } else {
        (20.0, 48.0, 12.0)
    };
    let side_chrome = pad_h + nav_btn_w + nav_gap;
    let stage_w_max = ((mon_w * 0.94).floor() - 2.0 * side_chrome).max(1.0);
    let hero_w = ((mon_w * 0.34).floor().clamp(400.0, 580.0)).min((stage_w_max * 0.85).floor());
    let stage_w = stage_w_max.min((hero_w * 2.12).floor());
    let panel_w = stage_w + 2.0 * side_chrome;
    let inner_w = (panel_w - 2.0 * pad_h).max(1.0);
    inner_w.min(hero_w)
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn approx_color(actual: [f32; 4], expected: rune::Color) -> bool {
    let a = expected.a;
    let exp = [
        linear_to_srgb(expected.r) * a,
        linear_to_srgb(expected.g) * a,
        linear_to_srgb(expected.b) * a,
        a,
    ];
    actual
        .iter()
        .zip(exp.iter())
        .all(|(x, y)| (x - y).abs() <= 0.02)
}

fn find_instance_at(instances: &[Instance], rect: [f32; 4]) -> Option<&Instance> {
    instances.iter().find(|inst| {
        inst.params[1] == 0.0
            && (inst.rect[0] - rect[0]).abs() <= 1.05
            && (inst.rect[1] - rect[1]).abs() <= 1.05
            && (inst.rect[2] - rect[2]).abs() <= 1.05
            && (inst.rect[3] - rect[3]).abs() <= 1.05
    })
}

fn text_under(elements: &[ElementInfo], key: &str) -> Option<String> {
    let parent = elements
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))?;
    let joined = elements
        .iter()
        .filter(|el| !el.exiting && el.path.starts_with(&parent.path))
        .filter_map(|el| el.text.as_deref())
        .collect::<Vec<_>>()
        .join("");
    Some(joined)
}

struct RenderEnv {
    overlay: ThemePickerOverlay,
    ctx: SurfaceContext,
    look: KylverLook,
}

fn theme_render_view(state: &RenderEnv, _cx: &mut Cx<RenderEnv>) -> El {
    state.overlay.render(&state.ctx, &state.look)
}

fn check_look_contrast(preset: &str, look: &KylverLook) -> Result<(), Failure> {
    let pill_bg = composite_srgb_over(look.bg_raised, look.bg_base);
    let clear_hover_bg = composite_srgb_over(look.kit.c.hover, pill_bg);
    let checks = [
        (
            "text",
            linear_contrast_ratio(look.text_strong, pill_bg),
            4.5,
        ),
        ("icon", linear_contrast_ratio(look.text_base, pill_bg), 4.5),
        (
            "clear-hover",
            linear_contrast_ratio(look.text_base, clear_hover_bg),
            3.0,
        ),
        (
            "border-vs-raised",
            linear_contrast_ratio(look.text_muted, pill_bg),
            3.0,
        ),
        (
            "border-vs-base",
            linear_contrast_ratio(look.text_muted, look.bg_base),
            3.0,
        ),
        (
            "caret",
            linear_contrast_ratio(look.kit.c.border_focus, pill_bg),
            3.0,
        ),
    ];
    for (name, ratio, min_ratio) in checks {
        if ratio < min_ratio {
            return Err(Failure::assert(
                "theme-filter-contrast",
                format!("preset `{preset}` {name} contrast {ratio:.2}:1 < {min_ratio:.1}:1"),
            ));
        }
    }
    Ok(())
}

fn check_clear_button(
    rt: &mut Runtime<RenderEnv>,
    look: &KylverLook,
    pill_rect: [f32; 4],
    pill_radii: [f32; 4],
    clear_el: &ElementInfo,
) -> Result<(), Failure> {
    if clear_el.role != "button" {
        return Err(Failure::assert(
            "theme-filter-clear-role",
            format!("expected role=button, got {:?}", clear_el.role),
        ));
    }
    let clear_rect = clear_el.rect;
    let contained = clear_rect[0] >= pill_rect[0] - 1.0
        && clear_rect[1] >= pill_rect[1] - 1.0
        && clear_rect[0] + clear_rect[2] <= pill_rect[0] + pill_rect[2] + 1.0
        && clear_rect[1] + clear_rect[3] <= pill_rect[1] + pill_rect[3] + 1.0;
    if !contained {
        return Err(Failure::assert(
            "theme-filter-clear-contained",
            format!("clear button {clear_rect:?} escaped filter pill {pill_rect:?}"),
        ));
    }
    if clear_rect[2] < 23.9 || clear_rect[3] < 23.9 {
        return Err(Failure::assert(
            "theme-filter-clear-size",
            format!("clear button smaller than 24px: {clear_rect:?}"),
        ));
    }
    rt.pointer_move(
        clear_rect[0] + clear_rect[2] * 0.5,
        clear_rect[1] + clear_rect[3] * 0.5,
    );
    rt.frame(0.016);
    let clear_inst = find_instance_at(&rt.instances, clear_rect).ok_or_else(|| {
        Failure::assert(
            "theme-filter-clear-instance",
            format!("missing hover instance for clear button {clear_rect:?}"),
        )
    })?;
    if look.roundness <= 0.0 {
        if clear_inst.radii != [0.0; 4] {
            return Err(Failure::assert(
                "theme-filter-clear-square-radii",
                format!("square clear radii {:?} != 0", clear_inst.radii),
            ));
        }
    } else {
        let expected = (pill_radii[0] - look.space.xs).max(0.0);
        if (clear_inst.radii[0] - expected).abs() > 0.05 {
            return Err(Failure::assert(
                "theme-filter-clear-concentric",
                format!(
                    "clear radius {:?} != pill {} - inset {} = {expected}",
                    clear_inst.radii, pill_radii[0], look.space.xs
                ),
            ));
        }
    }
    Ok(())
}

impl OverlayApp {
    pub(super) fn apply_theme(&mut self, action: OverlayAction) {
        use OverlayAction::*;
        match action {
            ThemeOpen { filter } => {
                self.theme_picker
                    .dispatch_action(ThemePickerAction::Open { filter });
                self.theme_dirty = true;
            }
            ThemeClose => {
                self.theme_picker
                    .dispatch_action(ThemePickerAction::Close { reason: "test" });
                self.theme_dirty = true;
            }
            ThemeType(text) => {
                self.theme_picker
                    .dispatch_action(ThemePickerAction::TypeText(text));
                self.theme_dirty = true;
            }
            ThemeBackspace => {
                self.theme_picker
                    .dispatch_action(ThemePickerAction::Backspace);
                self.theme_dirty = true;
            }
            ThemeClearFilter => {
                self.theme_picker
                    .dispatch_action(ThemePickerAction::ClearFilter);
                self.theme_dirty = true;
            }
            ThemeEscape => {
                self.theme_picker.dispatch_action(ThemePickerAction::Escape);
                self.theme_dirty = true;
            }
            ThemeStep(delta) => {
                self.theme_picker
                    .dispatch_action(ThemePickerAction::Step(delta));
                self.theme_dirty = true;
            }
            ThemeSetViewport {
                width,
                height,
                font_scale,
                preset_idx,
                roundness,
            } => {
                self.theme_viewport = ThemeViewport {
                    width,
                    height,
                    font_scale,
                    preset_idx,
                    roundness,
                };
                self.theme_dirty = true;
            }
            _ => unreachable!("expected theme picker action"),
        }
    }

    pub(super) fn check_theme_picker(&mut self) -> Result<(), Failure> {
        if !self.theme_dirty {
            return Ok(());
        }
        self.theme_dirty = false;
        let (opened, filter, active_slug) = self
            .theme_picker
            .state_handle()
            .lock()
            .map(|s| {
                (
                    s.opened,
                    s.filter.clone(),
                    s.current_entry().map(|e| e.slug.clone()),
                )
            })
            .map_err(|_| Failure::assert("theme-lock", "theme picker mutex poisoned"))?;
        if !opened {
            return Ok(());
        }
        let presets = kylver_tokens::bundled_preset_names();
        let preset_name = presets[self.theme_viewport.preset_idx % presets.len()];
        let mut tokens = kylver_tokens::preset_by_name(preset_name).ok_or_else(|| {
            Failure::assert(
                "theme-preset-load",
                format!("preset `{preset_name}` failed to load"),
            )
        })?;
        tokens.typography.base_size = 12.0 * self.theme_viewport.font_scale;
        if let Some(roundness) = self.theme_viewport.roundness {
            tokens.roundness = roundness;
        }
        let look = KylverLook::from_tokens(&tokens);
        check_look_contrast(preset_name, &look)?;

        let mut snap = crate::start_menu::blank_shell_snapshot();
        snap.theme.tokens = tokens;
        let output_size = (self.theme_viewport.width, self.theme_viewport.height);
        let ctx = SurfaceContext::new(
            THEME_PICKER_MODAL_ID,
            Arc::new(snap),
            None,
            output_size,
            1.0,
            true,
        );
        let overlay = ThemePickerOverlay::new(
            None,
            kylver_shell_ui::default_image_cache(),
            self.hdr_dispatcher.clone(),
        );
        *overlay
            .state_handle()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = self
            .theme_picker
            .state_handle()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let env = RenderEnv {
            overlay,
            ctx,
            look: look.clone(),
        };
        let mut rt = Runtime::new(env, theme_render_view, output_size, Env::new(true, 1.0));
        rt.frame(0.016);
        let els = rt.elements();

        if filter.is_empty() {
            let any_filter = els.iter().any(|el| {
                !el.exiting
                    && matches!(
                        el.key.as_deref(),
                        Some("theme-filter-pill" | "theme-filter-clear" | "theme-filter-text")
                    )
            });
            if any_filter {
                return Err(Failure::assert(
                    "theme-filter-hidden-when-empty",
                    "filter pill elements rendered while filter was empty".to_owned(),
                ));
            }
            return Ok(());
        }

        let pill = els
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some("theme-filter-pill"))
            .cloned()
            .ok_or_else(|| {
                Failure::assert(
                    "theme-filter-pill-present",
                    format!("filter pill missing for non-empty filter {filter:?}"),
                )
            })?;
        let max_w = pill_max_width_bound(output_size);
        if pill.rect[2] > max_w + 1.0 {
            return Err(Failure::assert(
                "theme-filter-pill-width-bounded",
                format!(
                    "filter pill width {} exceeded inner_w.min(hero_w)={} at {output_size:?} scale={}",
                    pill.rect[2], max_w, self.theme_viewport.font_scale
                ),
            ));
        }
        if let Some(slug) = active_slug
            && let Some(card) = els
                .iter()
                .find(|el| !el.exiting && el.key.as_deref() == Some(&format!("theme-card:{slug}")))
            && pill.rect[2] > card.rect[2] + 1.0
        {
            return Err(Failure::assert(
                "theme-filter-pill-bounded-by-hero",
                format!(
                    "filter pill width {} exceeded hero card width {} at {output_size:?}",
                    pill.rect[2], card.rect[2]
                ),
            ));
        }
        if pill.rect[3] < 31.9 {
            return Err(Failure::assert(
                "theme-filter-pill-min-height",
                format!("filter pill height {} < 32px", pill.rect[3]),
            ));
        }
        if let Some(rendered_text) = text_under(&els, "theme-filter-text")
            && (rendered_text.contains('\n') || rendered_text.contains('\r'))
        {
            return Err(Failure::assert(
                "theme-filter-newline-sanitized",
                format!("filter pill text retained newline: {rendered_text:?}"),
            ));
        }
        let pill_inst = find_instance_at(&rt.instances, pill.rect).ok_or_else(|| {
            Failure::assert(
                "theme-filter-pill-instance",
                format!("missing rendered instance for filter pill {:?}", pill.rect),
            )
        })?;
        if (pill_inst.params[0] - 1.0).abs() > 0.05 {
            return Err(Failure::assert(
                "theme-filter-pill-border-width",
                format!("filter pill border width {} != 1.0", pill_inst.params[0]),
            ));
        }
        if !approx_color(pill_inst.border, look.text_muted) {
            return Err(Failure::assert(
                "theme-filter-pill-border-contrast-color",
                format!(
                    "filter pill border {:?} != text_muted {:?}",
                    pill_inst.border, look.text_muted
                ),
            ));
        }
        if approx_color(pill_inst.border, look.kit.c.border_focus) {
            return Err(Failure::assert(
                "theme-filter-pill-border-not-focus",
                "filter pill border used focus accent color".to_owned(),
            ));
        }
        let clear_el = els
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some("theme-filter-clear"))
            .cloned()
            .ok_or_else(|| {
                Failure::assert(
                    "theme-filter-clear-present",
                    "theme-filter-clear missing when filter non-empty".to_owned(),
                )
            })?;
        let pill_radii = pill_inst.radii;
        check_clear_button(&mut rt, &look, pill.rect, pill_radii, &clear_el)
    }
}
