// SPDX-License-Identifier: MIT

use kylver_core::{DecorationStyle, Rect, WindowId, WindowPose};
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
        requested_style: DecorationStyle,
        client_prefers_csd: bool,
        is_fullscreen: bool,
    ) -> DecorationStyle {
        negotiate_decoration_style(
            self.mode,
            requested_style,
            client_prefers_csd,
            is_fullscreen,
        )
    }
}

#[must_use]
pub const fn negotiate_decoration_style(
    policy: SsdNegotiationMode,
    requested_style: DecorationStyle,
    client_prefers_csd: bool,
    is_fullscreen: bool,
) -> DecorationStyle {
    if is_fullscreen || matches!(requested_style, DecorationStyle::None) {
        return DecorationStyle::None;
    }

    if !client_prefers_csd {
        return requested_style;
    }

    match policy {
        SsdNegotiationMode::ForceSsd => requested_style,
        SsdNegotiationMode::AllowCsd => DecorationStyle::None,
        SsdNegotiationMode::PreferSsd => match requested_style {
            DecorationStyle::FloatingTitlebar => DecorationStyle::TilingBorder,
            DecorationStyle::TilingBorder => DecorationStyle::TilingBorder,
            DecorationStyle::TabStrip => DecorationStyle::TabStrip,
            DecorationStyle::None => DecorationStyle::None,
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
}

#[derive(Debug, Clone, PartialEq)]
pub struct SsdWindowSpec {
    pub window_id: WindowId,
    pub title: String,
    pub app_id: String,
    pub style: DecorationStyle,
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
    pub tab_gap: f32,
    pub tab_close_size: f32,
    pub outer_radius: f32,
    pub inner_radius_unfocused: f32,
    pub inner_radius_focused: f32,
    pub button_radius: f32,
}

impl SsdMetrics {
    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens) -> Self {
        let space = tokens.space.normalized();
        let base_radius = if tokens.base_radius.is_finite() {
            tokens.base_radius.clamp(0.0, 32.0)
        } else {
            4.0
        };
        let border_width_unfocused = DEFAULT_UNFOCUSED_BORDER_PX;
        let border_width_focused = DEFAULT_FOCUSED_BORDER_PX;
        let resize_handle_thickness = DEFAULT_RESIZE_HANDLE_PX;

        let button_gap = space.xs.clamp(2.0, 8.0);
        let header_padding_x = space.sm.clamp(4.0, 16.0);
        let button_size = DEFAULT_CONTROL_TARGET_PX;
        let tab_gap = space.xs.clamp(2.0, 8.0);
        let tab_close_size = DEFAULT_CONTROL_TARGET_PX;

        // Keep chrome tall enough for 32x32 targets clear of the 4px top resize handle,
        // the 2px active tab underline, and the 1px bottom divider (40px inner row + 1px divider).
        let min_chrome_height = DEFAULT_CONTROL_TARGET_PX + 9.0;
        let titlebar_height = space
            .bar_height
            .max(min_chrome_height)
            .clamp(min_chrome_height, 56.0);
        let tab_strip_height = space
            .bar_height
            .max(min_chrome_height)
            .clamp(min_chrome_height, 56.0);

        // Window frame outer radius uses `2 × base_radius` (8px at default 4px / 100% roundness,
        // 0px at 0% roundness, 16px at 200% roundness).
        let outer_base = base_radius * 2.0;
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
            button_size,
            button_gap,
            header_padding_x,
            tab_gap,
            tab_close_size,
            outer_radius,
            inner_radius_unfocused,
            inner_radius_focused,
            button_radius,
        }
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
    pub const fn content_radius(&self, style: DecorationStyle, state: SsdWindowState) -> f32 {
        match style {
            DecorationStyle::None => self.outer_radius,
            DecorationStyle::TilingBorder
            | DecorationStyle::TabStrip
            | DecorationStyle::FloatingTitlebar => match state {
                SsdWindowState::Normal => self.inner_radius_unfocused,
                SsdWindowState::Focused | SsdWindowState::Grabbed | SsdWindowState::DropTarget => {
                    self.inner_radius_focused
                }
            },
        }
    }

    #[must_use]
    pub fn insets(&self, style: DecorationStyle, state: SsdWindowState) -> SsdInsets {
        let bw = self.border_width(state);
        match style {
            DecorationStyle::None => SsdInsets::ZERO,
            DecorationStyle::TilingBorder => SsdInsets::uniform(bw),
            DecorationStyle::TabStrip => SsdInsets {
                top: bw + self.tab_strip_height,
                right: bw,
                bottom: bw,
                left: bw,
            },
            DecorationStyle::FloatingTitlebar => SsdInsets {
                top: bw + self.titlebar_height,
                right: bw,
                bottom: bw,
                left: bw,
            },
        }
    }

    #[must_use]
    pub fn chrome_insets(&self, style: DecorationStyle) -> SsdInsets {
        match style {
            DecorationStyle::None | DecorationStyle::TilingBorder => SsdInsets::ZERO,
            DecorationStyle::TabStrip => SsdInsets {
                top: sanitize_non_neg(self.tab_strip_height),
                ..SsdInsets::ZERO
            },
            DecorationStyle::FloatingTitlebar => SsdInsets {
                top: sanitize_non_neg(self.titlebar_height),
                ..SsdInsets::ZERO
            },
        }
    }
}

#[must_use]
pub fn compute_ssd_insets(
    style: DecorationStyle,
    state: SsdWindowState,
    tokens: &SemanticTokens,
) -> SsdInsets {
    SsdMetrics::from_tokens(tokens).insets(style, state)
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
    fn negotiate_fullscreen_always_disables_decorations() {
        let modes = [
            SsdNegotiationMode::PreferSsd,
            SsdNegotiationMode::ForceSsd,
            SsdNegotiationMode::AllowCsd,
        ];
        let styles = [
            DecorationStyle::None,
            DecorationStyle::TilingBorder,
            DecorationStyle::TabStrip,
            DecorationStyle::FloatingTitlebar,
        ];
        for mode in modes {
            let policy = SsdNegotiationPolicy::new(mode);
            for style in styles {
                for client_prefers_csd in [false, true] {
                    assert_eq!(
                        negotiate_decoration_style(mode, style, client_prefers_csd, true),
                        DecorationStyle::None
                    );
                    assert_eq!(
                        policy.negotiate(style, client_prefers_csd, true),
                        DecorationStyle::None
                    );
                }
            }
        }
    }

    #[test]
    fn negotiate_decoration_style_handles_all_modes_for_ssd_and_csd_clients() {
        let styles = [
            DecorationStyle::None,
            DecorationStyle::TilingBorder,
            DecorationStyle::TabStrip,
            DecorationStyle::FloatingTitlebar,
        ];

        // When client does not prefer CSD, every policy honors the layout's requested style.
        for mode in [
            SsdNegotiationMode::PreferSsd,
            SsdNegotiationMode::ForceSsd,
            SsdNegotiationMode::AllowCsd,
        ] {
            for style in styles {
                assert_eq!(negotiate_decoration_style(mode, style, false, false), style);
            }
        }

        // ForceSsd keeps every requested style even when the client prefers CSD.
        for style in styles {
            assert_eq!(
                negotiate_decoration_style(SsdNegotiationMode::ForceSsd, style, true, false),
                style
            );
        }

        // AllowCsd drops all server-side chrome when the client prefers CSD.
        for style in styles {
            assert_eq!(
                negotiate_decoration_style(SsdNegotiationMode::AllowCsd, style, true, false),
                DecorationStyle::None
            );
        }

        // PreferSsd avoids double titlebars on CSD floating clients while keeping layout borders
        // and container tab strips.
        let prefer =
            |style| negotiate_decoration_style(SsdNegotiationMode::PreferSsd, style, true, false);
        assert_eq!(
            [
                prefer(DecorationStyle::FloatingTitlebar),
                prefer(DecorationStyle::TabStrip),
                prefer(DecorationStyle::TilingBorder),
                prefer(DecorationStyle::None),
            ],
            [
                DecorationStyle::TilingBorder,
                DecorationStyle::TabStrip,
                DecorationStyle::TilingBorder,
                DecorationStyle::None,
            ]
        );
    }

    #[test]
    fn ssd_insets_and_rect_conversions_match_all_styles_and_states() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);

        assert_eq!(
            metrics.insets(DecorationStyle::None, SsdWindowState::Normal),
            SsdInsets::ZERO
        );
        assert_eq!(
            metrics.insets(DecorationStyle::None, SsdWindowState::Focused),
            SsdInsets::ZERO
        );
        assert!(SsdInsets::ZERO.is_zero());

        // TilingBorder: 1px unfocused, 2px focused / grabbed / drop-target.
        assert_eq!(
            metrics.insets(DecorationStyle::TilingBorder, SsdWindowState::Normal),
            SsdInsets::uniform(1.0)
        );
        for active_state in [
            SsdWindowState::Focused,
            SsdWindowState::Grabbed,
            SsdWindowState::DropTarget,
        ] {
            assert_eq!(
                metrics.insets(DecorationStyle::TilingBorder, active_state),
                SsdInsets::uniform(2.0)
            );
        }

        // TabStrip: border + tab_strip_height on top, border on left/right/bottom.
        let tab_insets =
            compute_ssd_insets(DecorationStyle::TabStrip, SsdWindowState::Focused, &tokens);
        assert_eq!(
            tab_insets,
            SsdInsets {
                top: 2.0 + metrics.tab_strip_height,
                left: 2.0,
                right: 2.0,
                bottom: 2.0,
            }
        );

        // FloatingTitlebar: border + titlebar_height on top, border on left/right/bottom.
        let float_insets = compute_ssd_insets(
            DecorationStyle::FloatingTitlebar,
            SsdWindowState::Normal,
            &tokens,
        );
        let expected_float = SsdInsets {
            top: 1.0 + metrics.titlebar_height,
            left: 1.0,
            right: 1.0,
            bottom: 1.0,
        };
        assert_eq!(
            (
                float_insets,
                float_insets.horizontal(),
                float_insets.vertical()
            ),
            (expected_float, 2.0, 2.0 + metrics.titlebar_height)
        );
        assert_inset_rect_round_trip(float_insets);
    }

    fn assert_inset_rect_round_trip(float_insets: SsdInsets) {
        let outer = Rect::new(40.0, 60.0, 800.0, 600.0);
        let content = float_insets.content_rect(outer);
        assert_eq!(
            (content, float_insets.outer_rect(content)),
            (
                Rect::new(
                    41.0,
                    60.0 + float_insets.top,
                    798.0,
                    600.0 - float_insets.top - 1.0
                ),
                outer,
            )
        );

        let tiny = float_insets.content_rect(Rect::new(0.0, 0.0, 1.0, 10.0));
        assert_eq!((tiny.width, tiny.height), (0.0, 0.0));
    }

    #[test]
    fn without_border_zeros_borders_and_matches_outer_radius() {
        let tokens = SemanticTokens::dark_default();
        let base = SsdMetrics::from_tokens(&tokens);
        let borderless = base.without_border();

        assert_eq!(
            (
                borderless.border_width(SsdWindowState::Normal),
                borderless.border_width(SsdWindowState::Focused),
                borderless.titlebar_height,
                borderless.tab_strip_height,
                borderless.button_size,
                borderless.outer_radius,
                borderless
                    .content_radius(DecorationStyle::FloatingTitlebar, SsdWindowState::Focused),
            ),
            (
                0.0,
                0.0,
                base.titlebar_height,
                base.tab_strip_height,
                base.button_size,
                base.outer_radius,
                base.outer_radius,
            )
        );
        assert_eq!(
            (
                borderless.insets(DecorationStyle::TilingBorder, SsdWindowState::Focused),
                borderless.insets(DecorationStyle::FloatingTitlebar, SsdWindowState::Focused),
                borderless.insets(DecorationStyle::TabStrip, SsdWindowState::Normal),
            ),
            (
                SsdInsets::ZERO,
                SsdInsets {
                    top: base.titlebar_height,
                    right: 0.0,
                    bottom: 0.0,
                    left: 0.0,
                },
                SsdInsets {
                    top: base.tab_strip_height,
                    right: 0.0,
                    bottom: 0.0,
                    left: 0.0,
                },
            )
        );
    }

    #[test]
    fn concentric_roundness_scales_cleanly_at_0_100_and_200_percent() {
        let mut tokens_0 = SemanticTokens::dark_default();
        tokens_0.roundness = SemanticTokens::roundness_from_percent(0);
        let m0 = SsdMetrics::from_tokens(&tokens_0);
        assert_eq!(
            (
                m0.outer_radius,
                m0.inner_radius_unfocused,
                m0.inner_radius_focused,
                m0.button_radius,
                m0.content_radius(DecorationStyle::FloatingTitlebar, SsdWindowState::Focused),
            ),
            (0.0, 0.0, 0.0, 0.0, 0.0)
        );

        let mut tokens_100 = SemanticTokens::dark_default();
        tokens_100.roundness = SemanticTokens::roundness_from_percent(100);
        let m100 = SsdMetrics::from_tokens(&tokens_100);
        assert_eq!(
            (
                m100.outer_radius,
                m100.inner_radius_unfocused,
                m100.inner_radius_focused,
                m100.button_radius,
                m100.content_radius(DecorationStyle::TilingBorder, SsdWindowState::Normal),
                m100.content_radius(DecorationStyle::TilingBorder, SsdWindowState::Focused),
                m100.content_radius(DecorationStyle::None, SsdWindowState::Focused),
            ),
            (8.0, 7.0, 6.0, 4.0, 7.0, 6.0, 8.0)
        );

        let mut tokens_200 = SemanticTokens::dark_default();
        tokens_200.roundness = SemanticTokens::roundness_from_percent(200);
        let m200 = SsdMetrics::from_tokens(&tokens_200);
        assert_eq!(
            (
                m200.outer_radius,
                m200.inner_radius_unfocused,
                m200.inner_radius_focused,
                m200.button_radius,
            ),
            (16.0, 15.0, 14.0, 8.0)
        );
    }

    fn metric_edge_cases() -> [SemanticTokens; 5] {
        let default = SemanticTokens::dark_default();

        let mut non_finite = SemanticTokens::dark_default();
        non_finite.base_radius = f32::NAN;
        non_finite.roundness = f32::INFINITY;
        non_finite.space.bar_height = f32::NAN;
        non_finite.space.xs = f32::NEG_INFINITY;
        non_finite.space.sm = f32::INFINITY;

        let mut negative = SemanticTokens::dark_default();
        negative.base_radius = -12.5;
        negative.roundness = -0.5;
        negative.space.bar_height = -10.0;
        negative.space.xs = -4.0;
        negative.space.sm = -2.0;

        let mut huge = SemanticTokens::dark_default();
        huge.base_radius = 999.0;
        huge.roundness = 42.0;
        huge.space.bar_height = 500.0;
        huge.space.xs = 250.0;
        huge.space.sm = 300.0;

        let mut fractional = SemanticTokens::dark_default();
        fractional.base_radius = 7.25;
        fractional.roundness = 1.37;
        fractional.space.bar_height = 31.5;
        fractional.space.xs = 3.25;
        fractional.space.sm = 9.75;
        [default, non_finite, negative, huge, fractional]
    }

    fn metrics_bits(m: &SsdMetrics) -> [u32; 14] {
        [
            m.titlebar_height.to_bits(),
            m.tab_strip_height.to_bits(),
            m.border_width_unfocused.to_bits(),
            m.border_width_focused.to_bits(),
            m.resize_handle_thickness.to_bits(),
            m.button_size.to_bits(),
            m.button_gap.to_bits(),
            m.header_padding_x.to_bits(),
            m.tab_gap.to_bits(),
            m.tab_close_size.to_bits(),
            m.outer_radius.to_bits(),
            m.inner_radius_unfocused.to_bits(),
            m.inner_radius_focused.to_bits(),
            m.button_radius.to_bits(),
        ]
    }

    #[test]
    fn from_tokens_matches_normalized_bit_for_bit_for_edge_and_non_finite_values() {
        for raw in &metric_edge_cases() {
            let direct = SsdMetrics::from_tokens(raw);
            let normalized = SsdMetrics::from_tokens(&raw.clone().normalized());
            assert_eq!(metrics_bits(&direct), metrics_bits(&normalized));
        }
    }

    #[test]
    fn mask_corner_radii_squares_corners_adjoining_positive_edges() {
        let r = [4.0, 6.0, 8.0, 10.0];
        assert_eq!(SsdInsets::ZERO.mask_corner_radii(r), r);
        assert_eq!(
            SsdInsets {
                top: 1.0,
                ..SsdInsets::ZERO
            }
            .mask_corner_radii(r),
            [0.0, 0.0, 8.0, 10.0]
        );
        assert_eq!(
            SsdInsets {
                right: 1.0,
                ..SsdInsets::ZERO
            }
            .mask_corner_radii(r),
            [4.0, 0.0, 0.0, 10.0]
        );
        assert_eq!(
            SsdInsets {
                bottom: 1.0,
                ..SsdInsets::ZERO
            }
            .mask_corner_radii(r),
            [4.0, 6.0, 0.0, 0.0]
        );
        assert_eq!(
            SsdInsets {
                left: 1.0,
                ..SsdInsets::ZERO
            }
            .mask_corner_radii(r),
            [0.0, 6.0, 8.0, 0.0]
        );
        assert_eq!(
            SsdInsets {
                top: 2.0,
                left: 3.0,
                ..SsdInsets::ZERO
            }
            .mask_corner_radii(r),
            [0.0, 0.0, 8.0, 0.0]
        );
        assert_eq!(
            SsdInsets {
                bottom: 2.0,
                right: 3.0,
                ..SsdInsets::ZERO
            }
            .mask_corner_radii(r),
            [4.0, 0.0, 0.0, 0.0]
        );
        assert_eq!(
            SsdInsets {
                top: 2.0,
                bottom: 2.0,
                ..SsdInsets::ZERO
            }
            .mask_corner_radii(r),
            [0.0; 4]
        );
        assert_eq!(
            SsdInsets {
                left: 2.0,
                right: 2.0,
                ..SsdInsets::ZERO
            }
            .mask_corner_radii(r),
            [0.0; 4]
        );
        assert_eq!(SsdInsets::uniform(1.0).mask_corner_radii(r), [0.0; 4]);
        assert_eq!(
            SsdInsets {
                top: -5.0,
                right: f32::NAN,
                bottom: f32::NEG_INFINITY,
                left: 0.0,
            }
            .mask_corner_radii(r),
            r
        );
    }

    #[test]
    fn chrome_insets_excludes_plain_tiling_border() {
        let metrics = SsdMetrics::from_tokens(&SemanticTokens::dark_default());
        assert_eq!(
            metrics.chrome_insets(DecorationStyle::None),
            SsdInsets::ZERO
        );
        assert!(
            !metrics
                .insets(DecorationStyle::TilingBorder, SsdWindowState::Focused)
                .is_zero()
        );
        assert_eq!(
            metrics.chrome_insets(DecorationStyle::TilingBorder),
            SsdInsets::ZERO
        );
        assert_eq!(
            metrics.chrome_insets(DecorationStyle::FloatingTitlebar),
            SsdInsets {
                top: metrics.titlebar_height,
                ..SsdInsets::ZERO
            }
        );
        assert_eq!(
            metrics.chrome_insets(DecorationStyle::TabStrip),
            SsdInsets {
                top: metrics.tab_strip_height,
                ..SsdInsets::ZERO
            }
        );
    }
}
