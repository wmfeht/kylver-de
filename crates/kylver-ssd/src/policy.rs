// SPDX-License-Identifier: MIT

use kylver_core::{
    ButtonSide, ButtonStyle, ChromeDivider, ChromeMode, ChromeSpec, MAX_COMPACT_INDICATOR_PX,
    MAX_TITLEBAR_BUTTONS, MIN_COMPACT_INDICATOR_PX, Rect, TabCloseVisibility, TabStyle,
    TitlebarAlign, TitlebarButton, WindowId, WindowPose,
};
use kylver_tokens::SemanticTokens;

use crate::hit_test::SsdHitZone;

pub const DEFAULT_UNFOCUSED_BORDER_PX: f32 = 1.0;
pub const DEFAULT_FOCUSED_BORDER_PX: f32 = 2.0;
pub const DEFAULT_RESIZE_HANDLE_PX: f32 = 6.0;
pub const DEFAULT_CONTROL_TARGET_PX: f32 = 32.0;
pub const DEFAULT_CONTROL_ICON_PX: f32 = 16.0;
pub const DEFAULT_TAB_INDICATOR_PX: f32 = 2.0;
pub const DEFAULT_TAB_CLOSE_PAD_PX: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SsdNegotiationMode {
    #[default]
    PreferSsd,
    ForceSsd,
    AllowCsd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SsdNegotiationPolicy {
    pub mode: SsdNegotiationMode,
}

impl SsdNegotiationPolicy {
    #[must_use]
    pub const fn new(mode: SsdNegotiationMode) -> Self {
        Self { mode }
    }

    #[must_use]
    pub const fn negotiate(
        self,
        requested: ChromeMode,
        client_prefers_csd: bool,
        is_fullscreen: bool,
    ) -> ChromeMode {
        negotiate_chrome_mode(self.mode, requested, client_prefers_csd, is_fullscreen)
    }
}

#[must_use]
pub const fn negotiate_chrome_mode(
    policy: SsdNegotiationMode,
    requested: ChromeMode,
    client_prefers_csd: bool,
    is_fullscreen: bool,
) -> ChromeMode {
    if is_fullscreen || matches!(requested, ChromeMode::None) {
        return ChromeMode::None;
    }

    if !client_prefers_csd {
        return requested;
    }

    match policy {
        SsdNegotiationMode::ForceSsd => requested,
        SsdNegotiationMode::AllowCsd => ChromeMode::None,
        SsdNegotiationMode::PreferSsd => match requested {
            ChromeMode::Titlebar | ChromeMode::None => ChromeMode::None,
            ChromeMode::TabStrip => ChromeMode::TabStrip,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SsdInsets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl SsdInsets {
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    #[must_use]
    pub fn uniform(px: f32) -> Self {
        let clamped = sanitize_non_neg(px);
        Self {
            top: clamped,
            right: clamped,
            bottom: clamped,
            left: clamped,
        }
    }

    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.top == 0.0 && self.right == 0.0 && self.bottom == 0.0 && self.left == 0.0
    }

    #[must_use]
    pub fn horizontal(&self) -> f32 {
        self.left + self.right
    }

    #[must_use]
    pub fn vertical(&self) -> f32 {
        self.top + self.bottom
    }

    fn sanitized(&self) -> Self {
        Self {
            left: sanitize_non_neg(self.left),
            right: sanitize_non_neg(self.right),
            top: sanitize_non_neg(self.top),
            bottom: sanitize_non_neg(self.bottom),
        }
    }

    #[must_use]
    pub fn content_rect(&self, outer: Rect) -> Rect {
        let inset = self.sanitized();

        Rect::new(
            outer.x + inset.left,
            outer.y + inset.top,
            (outer.width - inset.left - inset.right).max(0.0),
            (outer.height - inset.top - inset.bottom).max(0.0),
        )
    }

    #[must_use]
    pub fn outer_rect(&self, content: Rect) -> Rect {
        let inset = self.sanitized();

        Rect::new(
            content.x - inset.left,
            content.y - inset.top,
            (content.width.max(0.0) + inset.left + inset.right).max(0.0),
            (content.height.max(0.0) + inset.top + inset.bottom).max(0.0),
        )
    }

    #[must_use]
    pub fn mask_corner_radii(&self, radii: [f32; 4]) -> [f32; 4] {
        let inset = self.sanitized();
        let has_top = inset.top > 0.0;
        let has_right = inset.right > 0.0;
        let has_bottom = inset.bottom > 0.0;
        let has_left = inset.left > 0.0;
        [
            if has_top || has_left { 0.0 } else { radii[0] },
            if has_top || has_right { 0.0 } else { radii[1] },
            if has_bottom || has_right {
                0.0
            } else {
                radii[2]
            },
            if has_bottom || has_left {
                0.0
            } else {
                radii[3]
            },
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SsdWindowState {
    #[default]
    Normal,
    Focused,
    Grabbed,
    DropTarget,
}

impl SsdWindowState {
    #[must_use]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Normal)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SsdTabItem {
    pub window_id: WindowId,
    pub title: String,
    pub app_id: String,
    pub active: bool,
    pub focused: bool,
    pub urgent: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SsdWindowSpec {
    pub window_id: WindowId,
    pub title: String,
    pub app_id: String,
    pub chrome_mode: ChromeMode,
    pub chrome: ChromeSpec,
    pub state: SsdWindowState,
    pub is_floating: bool,
    pub is_maximized: bool,
    pub pose: WindowPose,
    pub tabs: Vec<SsdTabItem>,
    pub hovered_zone: Option<SsdHitZone>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SsdMetrics {
    pub titlebar_height: f32,
    pub tab_strip_height: f32,
    pub border_width_unfocused: f32,
    pub border_width_focused: f32,
    pub resize_handle_thickness: f32,
    pub button_size: f32,
    pub button_gap: f32,
    pub header_padding_x: f32,
    pub tab_padding_x: f32,
    pub tab_padding_y: f32,
    pub tab_gap: f32,
    pub tab_close_size: f32,
    pub tab_indicator_height: f32,
    pub titlebar_divider_px: f32,
    pub tab_divider_px: f32,
    pub outer_radius: f32,
    pub inner_radius_unfocused: f32,
    pub inner_radius_focused: f32,
    pub button_radius: f32,
    pub title_align: TitlebarAlign,
    pub button_side: ButtonSide,
    pub button_style: ButtonStyle,
    pub tab_style: TabStyle,
    pub tab_close_visibility: TabCloseVisibility,
    pub buttons: [TitlebarButton; MAX_TITLEBAR_BUTTONS],
    pub button_count: u8,
}

impl SsdMetrics {
    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens) -> Self {
        Self::from_tokens_and_chrome(tokens, &ChromeSpec::default())
    }

    #[must_use]
    pub fn from_tokens_and_chrome(tokens: &SemanticTokens, chrome: &ChromeSpec) -> Self {
        let space = tokens.space.normalized();
        let outer_base = tokens.window_outer_base_radius();
        let base_radius = outer_base * 0.5;
        let border_width_unfocused = DEFAULT_UNFOCUSED_BORDER_PX;
        let border_width_focused = DEFAULT_FOCUSED_BORDER_PX;
        let resize_handle_thickness = DEFAULT_RESIZE_HANDLE_PX;

        let default_gap = space.xs.clamp(2.0, 8.0);
        let default_pad = space.sm.clamp(4.0, 16.0);
        // Keep default chrome tall enough for 32x32 targets clear of the 4px top resize handle,
        // the 2px active tab underline, and the 1px bottom divider (40px inner row + 1px divider).
        let min_default_height = DEFAULT_CONTROL_TARGET_PX + 9.0;
        let default_height = space
            .bar_height
            .max(min_default_height)
            .clamp(min_default_height, 56.0);

        let tb = &chrome.titlebar;
        let ts = &chrome.tab_strip;
        let titlebar_height = if tb.enabled {
            tb.height.unwrap_or(default_height).clamp(24.0, 64.0)
        } else {
            0.0
        };
        let tab_strip_height = if ts.enabled {
            ts.height.unwrap_or(default_height).clamp(24.0, 64.0)
        } else {
            0.0
        };

        let mut buttons = [TitlebarButton::Close; MAX_TITLEBAR_BUTTONS];
        let mut button_count = 0usize;
        for &btn in &tb.buttons {
            if button_count >= MAX_TITLEBAR_BUTTONS {
                break;
            }
            buttons[button_count] = btn;
            button_count += 1;
        }

        let outer_radius = tokens.scaled_radius(outer_base);
        let inner_radius_unfocused =
            tokens.concentric_inner_radius(outer_base, border_width_unfocused);
        let inner_radius_focused = tokens.concentric_inner_radius(outer_base, border_width_focused);
        let button_radius = tokens.scaled_radius(base_radius);

        Self {
            titlebar_height,
            tab_strip_height,
            border_width_unfocused,
            border_width_focused,
            resize_handle_thickness,
            button_size: tb
                .button_size
                .unwrap_or(DEFAULT_CONTROL_TARGET_PX)
                .clamp(16.0, 40.0),
            button_gap: tb.button_gap.unwrap_or(default_gap).clamp(0.0, 24.0),
            header_padding_x: tb.padding_x.unwrap_or(default_pad).clamp(0.0, 32.0),
            tab_padding_x: ts.padding_x.unwrap_or(default_pad).clamp(0.0, 32.0),
            tab_padding_y: ts
                .padding_y
                .unwrap_or_else(|| 2.0_f32.min((tab_strip_height * 0.2).max(0.0)))
                .clamp(0.0, 16.0),
            tab_gap: ts.gap.unwrap_or(default_gap).clamp(0.0, 24.0),
            tab_close_size: ts
                .close_size
                .unwrap_or(DEFAULT_CONTROL_TARGET_PX)
                .clamp(16.0, 40.0),
            tab_indicator_height: if ts.style == TabStyle::Compact {
                (ts.compact_indicator_thickness as f32).clamp(
                    MIN_COMPACT_INDICATOR_PX as f32,
                    MAX_COMPACT_INDICATOR_PX as f32,
                )
            } else {
                ts.indicator_height.clamp(1.0, 6.0)
            },
            titlebar_divider_px: divider_px(tb.divider),
            tab_divider_px: divider_px(ts.divider),
            outer_radius,
            inner_radius_unfocused,
            inner_radius_focused,
            button_radius,
            title_align: tb.title_align,
            button_side: tb.button_side,
            button_style: tb.button_style,
            tab_style: ts.style,
            tab_close_visibility: ts.close_visibility,
            buttons,
            button_count: button_count as u8,
        }
    }

    #[must_use]
    pub fn titlebar_buttons(&self) -> &[TitlebarButton] {
        &self.buttons[..usize::from(self.button_count).min(MAX_TITLEBAR_BUTTONS)]
    }

    #[must_use]
    pub const fn without_border(self) -> Self {
        Self {
            border_width_unfocused: 0.0,
            border_width_focused: 0.0,
            inner_radius_unfocused: self.outer_radius,
            inner_radius_focused: self.outer_radius,
            ..self
        }
    }

    #[must_use]
    pub const fn border_width(&self, state: SsdWindowState) -> f32 {
        match state {
            SsdWindowState::Normal => self.border_width_unfocused,
            SsdWindowState::Focused | SsdWindowState::Grabbed | SsdWindowState::DropTarget => {
                self.border_width_focused
            }
        }
    }

    #[must_use]
    pub const fn content_radius(&self, mode: ChromeMode, state: SsdWindowState) -> f32 {
        match mode {
            ChromeMode::None => self.outer_radius,
            ChromeMode::TabStrip | ChromeMode::Titlebar => match state {
                SsdWindowState::Normal => self.inner_radius_unfocused,
                SsdWindowState::Focused | SsdWindowState::Grabbed | SsdWindowState::DropTarget => {
                    self.inner_radius_focused
                }
            },
        }
    }

    #[must_use]
    pub fn insets(&self, mode: ChromeMode, state: SsdWindowState) -> SsdInsets {
        let bw = self.border_width(state);
        match mode {
            ChromeMode::None => SsdInsets::uniform(bw),
            ChromeMode::TabStrip if self.tab_strip_height > 0.0 => SsdInsets {
                top: bw + self.tab_strip_height,
                right: bw,
                bottom: bw,
                left: bw,
            },
            ChromeMode::Titlebar if self.titlebar_height > 0.0 => SsdInsets {
                top: bw + self.titlebar_height,
                right: bw,
                bottom: bw,
                left: bw,
            },
            ChromeMode::TabStrip | ChromeMode::Titlebar => SsdInsets::uniform(bw),
        }
    }

    #[must_use]
    pub fn chrome_insets(&self, mode: ChromeMode) -> SsdInsets {
        match mode {
            ChromeMode::None => SsdInsets::ZERO,
            ChromeMode::TabStrip => SsdInsets {
                top: sanitize_non_neg(self.tab_strip_height),
                ..SsdInsets::ZERO
            },
            ChromeMode::Titlebar => SsdInsets {
                top: sanitize_non_neg(self.titlebar_height),
                ..SsdInsets::ZERO
            },
        }
    }
}

#[must_use]
pub fn compute_ssd_insets(
    mode: ChromeMode,
    state: SsdWindowState,
    tokens: &SemanticTokens,
) -> SsdInsets {
    SsdMetrics::from_tokens(tokens).insets(mode, state)
}

const fn divider_px(divider: ChromeDivider) -> f32 {
    match divider {
        ChromeDivider::None => 0.0,
        ChromeDivider::Subtle | ChromeDivider::Base | ChromeDivider::Accent => 1.0,
    }
}

#[inline]
fn sanitize_non_neg(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiate_fullscreen_always_disables_chrome() {
        let modes = [
            SsdNegotiationMode::PreferSsd,
            SsdNegotiationMode::ForceSsd,
            SsdNegotiationMode::AllowCsd,
        ];
        let chromes = [ChromeMode::None, ChromeMode::TabStrip, ChromeMode::Titlebar];
        for mode in modes {
            let policy = SsdNegotiationPolicy::new(mode);
            for chrome in chromes {
                for client_prefers_csd in [false, true] {
                    assert_eq!(
                        negotiate_chrome_mode(mode, chrome, client_prefers_csd, true),
                        ChromeMode::None
                    );
                    assert_eq!(
                        policy.negotiate(chrome, client_prefers_csd, true),
                        ChromeMode::None
                    );
                }
            }
        }
    }

    #[test]
    fn negotiate_chrome_mode_handles_all_modes_for_ssd_and_csd_clients() {
        let chromes = [ChromeMode::None, ChromeMode::TabStrip, ChromeMode::Titlebar];
        for mode in [
            SsdNegotiationMode::PreferSsd,
            SsdNegotiationMode::ForceSsd,
            SsdNegotiationMode::AllowCsd,
        ] {
            for chrome in chromes {
                assert_eq!(negotiate_chrome_mode(mode, chrome, false, false), chrome);
            }
        }
        for chrome in chromes {
            assert_eq!(
                negotiate_chrome_mode(SsdNegotiationMode::ForceSsd, chrome, true, false),
                chrome
            );
            assert_eq!(
                negotiate_chrome_mode(SsdNegotiationMode::AllowCsd, chrome, true, false),
                ChromeMode::None
            );
        }
        let prefer = |c| negotiate_chrome_mode(SsdNegotiationMode::PreferSsd, c, true, false);
        assert_eq!(
            [
                prefer(ChromeMode::Titlebar),
                prefer(ChromeMode::TabStrip),
                prefer(ChromeMode::None),
            ],
            [ChromeMode::None, ChromeMode::TabStrip, ChromeMode::None]
        );
    }

    #[test]
    fn ssd_insets_match_modes_and_disabled_chrome_recipe() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);

        assert_eq!(
            metrics.insets(ChromeMode::None, SsdWindowState::Normal),
            SsdInsets::uniform(1.0)
        );
        assert_eq!(
            metrics.insets(ChromeMode::None, SsdWindowState::Focused),
            SsdInsets::uniform(2.0)
        );
        assert_eq!(
            compute_ssd_insets(ChromeMode::TabStrip, SsdWindowState::Focused, &tokens),
            SsdInsets {
                top: 2.0 + metrics.tab_strip_height,
                left: 2.0,
                right: 2.0,
                bottom: 2.0,
            }
        );

        let mut disabled = ChromeSpec::default();
        disabled.titlebar.enabled = false;
        disabled.tab_strip.enabled = false;
        let dm = SsdMetrics::from_tokens_and_chrome(&tokens, &disabled).without_border();
        assert_eq!(
            dm.insets(ChromeMode::Titlebar, SsdWindowState::Focused),
            SsdInsets::ZERO
        );
        assert_eq!(
            dm.insets(ChromeMode::TabStrip, SsdWindowState::Focused),
            SsdInsets::ZERO
        );
    }

    #[test]
    fn compact_tab_style_uses_compact_indicator_thickness() {
        let tokens = SemanticTokens::dark_default();
        let mut chrome = ChromeSpec::default();
        chrome.tab_strip.style = TabStyle::Compact;
        chrome.tab_strip.indicator_height = 2.0;
        chrome.tab_strip.compact_indicator_thickness = 5;
        let compact_metrics = SsdMetrics::from_tokens_and_chrome(&tokens, &chrome);
        assert_eq!(compact_metrics.tab_indicator_height, 5.0);

        chrome.tab_strip.style = TabStyle::Pills;
        let pill_metrics = SsdMetrics::from_tokens_and_chrome(&tokens, &chrome);
        assert_eq!(pill_metrics.tab_indicator_height, 2.0);
    }
}
