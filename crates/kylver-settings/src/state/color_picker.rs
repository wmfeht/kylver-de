// SPDX-License-Identifier: MIT

use kylver_tokens::{Rgba, StyleColorRef, resolve_bar_background_color, resolve_window_style};
use rune::Tx;

use super::SettingsState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorLayerTarget {
    Border,
    Glow(usize),
    Shadow(usize),
    BarBackground,
}

impl ColorLayerTarget {
    #[must_use]
    pub const fn modal_title(self) -> &'static str {
        match self {
            Self::Border => "Custom border color",
            Self::Glow(_) => "Custom glow color",
            Self::Shadow(_) => "Custom shadow color",
            Self::BarBackground => "Custom bar background color",
        }
    }

    #[must_use]
    pub fn choice_id(self) -> String {
        match self {
            Self::Border => "window-styles-border-color".to_owned(),
            Self::Glow(idx) => format!("window-styles-glow-color-{idx}"),
            Self::Shadow(idx) => format!("window-styles-shadow-color-{idx}"),
            Self::BarBackground => "bar-background-color".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CustomColorPickerState {
    pub target: ColorLayerTarget,
    pub style_state: kylver_tokens::WindowStyleState,
    pub original_color: Rgba,
    pub hue: f32,
    pub sat: f32,
    pub val: f32,
    pub hex_draft: String,
    pub hex_error: Option<String>,
}

impl CustomColorPickerState {
    #[must_use]
    pub fn new(
        target: ColorLayerTarget,
        style_state: kylver_tokens::WindowStyleState,
        initial: Rgba,
    ) -> Self {
        let (hue, sat, val) = rgb_to_hsv(initial);
        Self {
            target,
            style_state,
            original_color: initial,
            hue,
            sat,
            val,
            hex_draft: initial.to_hex_rgb().to_ascii_uppercase(),
            hex_error: None,
        }
    }

    #[must_use]
    pub fn current_color(&self) -> Rgba {
        hsv_to_rgb(self.hue, self.sat, self.val)
    }

    #[must_use]
    pub fn subtitle(&self) -> String {
        match self.target {
            ColorLayerTarget::BarBackground => "Bar \u{00B7} Fixed across themes".to_owned(),
            _ => format!("{} \u{00B7} Fixed across themes", self.style_state.label()),
        }
    }

    pub fn set_sv(&mut self, sat: f32, val: f32) {
        self.sat = sat.clamp(0.0, 1.0);
        self.val = val.clamp(0.0, 1.0);
        self.hex_draft = self.current_color().to_hex_rgb().to_ascii_uppercase();
        self.hex_error = None;
    }

    pub fn set_hue(&mut self, hue: f32) {
        self.hue = hue.rem_euclid(360.0);
        self.hex_draft = self.current_color().to_hex_rgb().to_ascii_uppercase();
        self.hex_error = None;
    }

    pub fn set_hex_draft(&mut self, raw: String) {
        let trimmed = raw.trim().to_owned();
        self.hex_draft = raw;
        let normalized = if trimmed.starts_with('#') {
            trimmed
        } else {
            format!("#{trimmed}")
        };
        match Rgba::from_hex(&normalized) {
            Ok(rgba) if normalized.len() == 7 || normalized.len() == 4 => {
                let (h, s, v) = rgb_to_hsv(rgba);
                self.hue = h;
                self.sat = s;
                self.val = v;
                self.hex_error = None;
            }
            _ => {
                self.hex_error = Some("Enter a 6-digit hex color like #C5A3FF.".to_owned());
            }
        }
    }
}

impl SettingsState {
    pub fn open_custom_color_picker(&mut self, target: ColorLayerTarget, tx: &mut Tx) {
        let state = self.window_styles_ui.selected_state;
        let resolved = resolve_window_style(state, &self.theme_snapshot.tokens);
        let initial = match target {
            ColorLayerTarget::Border => resolved.border.color,
            ColorLayerTarget::Glow(idx) => resolved
                .glows
                .get(idx)
                .map_or(self.theme_snapshot.tokens.surface.accent, |g| g.color),
            ColorLayerTarget::Shadow(idx) => resolved
                .shadows
                .get(idx)
                .map_or(Rgba::from_rgb8(0, 0, 0), |s| s.color),
            ColorLayerTarget::BarBackground => {
                resolve_bar_background_color(&self.theme_snapshot.tokens)
                    .unwrap_or(self.theme_snapshot.tokens.surface.bar)
            }
        };
        let modal = CustomColorPickerState::new(target, state, initial);
        self.draft_edits.insert(
            "window-styles-custom-hex".to_owned(),
            rune::TextEdit::new(&modal.hex_draft),
        );
        self.window_styles_ui.custom_color_modal = Some(modal);
        self.open_choice = None;
        tx.focus("window-styles-custom-hex", true);
    }

    pub fn close_custom_color_picker(&mut self, tx: &mut Tx) {
        if let Some(modal) = self.window_styles_ui.custom_color_modal.take() {
            tx.focus(
                format!("settings-choice-toggle-{}", modal.target.choice_id()),
                true,
            );
        }
    }

    pub fn update_custom_color_sv(&mut self, sat: f32, val: f32) {
        self.update_custom_color_modal(|modal| modal.set_sv(sat, val));
    }

    pub fn update_custom_color_hue(&mut self, hue: f32) {
        self.update_custom_color_modal(|modal| modal.set_hue(hue));
    }

    fn update_custom_color_modal(&mut self, edit: impl FnOnce(&mut CustomColorPickerState)) {
        if let Some(modal) = self.window_styles_ui.custom_color_modal.as_mut() {
            edit(modal);
            let hex = modal.hex_draft.clone();
            self.draft_edits.insert(
                "window-styles-custom-hex".to_owned(),
                rune::TextEdit::new(&hex),
            );
        }
    }

    pub fn update_custom_color_hex(&mut self, raw: String) {
        if let Some(modal) = self.window_styles_ui.custom_color_modal.as_mut() {
            modal.set_hex_draft(raw);
        }
    }

    pub fn commit_custom_color_picker(&mut self, tx: &mut Tx) {
        let Some(modal) = self.window_styles_ui.custom_color_modal.clone() else {
            return;
        };
        if modal.hex_error.is_some() {
            return;
        }
        let color = StyleColorRef::Hex(modal.current_color());
        self.window_styles_ui.custom_color_modal = None;
        match modal.target {
            ColorLayerTarget::Border => self.set_window_style_border_color(color),
            ColorLayerTarget::Glow(idx) => self.set_window_style_glow_color(idx, color),
            ColorLayerTarget::Shadow(_) => self.set_window_style_shadow_color(color),
            ColorLayerTarget::BarBackground => self.set_bar_background_color(Some(color)),
        }
        tx.focus(
            format!("settings-choice-toggle-{}", modal.target.choice_id()),
            true,
        );
    }
}

#[must_use]
pub fn rgb_to_hsv(color: Rgba) -> (f32, f32, f32) {
    let r = color.r.clamp(0.0, 1.0);
    let g = color.g.clamp(0.0, 1.0);
    let b = color.b.clamp(0.0, 1.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let hue = if delta <= 1e-6 {
        0.0
    } else if (max - r).abs() <= 1e-6 {
        60.0 * (((g - b) / delta).rem_euclid(6.0))
    } else if (max - g).abs() <= 1e-6 {
        60.0 * (((b - r) / delta) + 2.0)
    } else {
        60.0 * (((r - g) / delta) + 4.0)
    };
    let sat = if max <= 1e-6 { 0.0 } else { delta / max };
    (hue, sat, max)
}

#[must_use]
pub fn hsv_to_rgb(hue: f32, sat: f32, val: f32) -> Rgba {
    let h = hue.rem_euclid(360.0);
    let s = sat.clamp(0.0, 1.0);
    let v = val.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Rgba::from_rgb8(
        ((r1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((g1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((b1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}
