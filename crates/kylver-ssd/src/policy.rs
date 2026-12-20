// SPDX-License-Identifier: MIT

//! CSD/SSD negotiation policy, semantic SSD metrics, frame insets, and per-window decoration
//! specifications.

use kylver_core::{DecorationStyle, Rect, WindowId, WindowPose};
use kylver_tokens::SemanticTokens;

use crate::hit_test::SsdHitZone;

/// Default crisp border thickness in logical pixels for unfocused windows.
pub const DEFAULT_UNFOCUSED_BORDER_PX: f32 = 1.0;

/// Default crisp border thickness in logical pixels for focused, grabbed, or drop-target windows.
pub const DEFAULT_FOCUSED_BORDER_PX: f32 = 2.0;

/// Default invisible outer resize grab thickness in logical pixels for floating windows.
pub const DEFAULT_RESIZE_HANDLE_PX: f32 = 6.0;

/// Compositor policy governing negotiation between Client-Side Decorations (CSD) and
/// Server-Side Decorations (SSD).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SsdNegotiationMode {
    /// Prefer server-side decorations: keep compositor layout chrome (`TilingBorder`, `TabStrip`),
    /// and downgrade `FloatingTitlebar` to `TilingBorder` when a client explicitly requests CSD so
    /// windows never display double titlebars.
    #[default]
    PreferSsd,
    /// Unconditionally enforce the compositor's requested [`DecorationStyle`] even when the client
    /// prefers CSD (fullscreen windows still resolve to [`DecorationStyle::None`]).
    ForceSsd,
    /// Honor client CSD preference completely by returning [`DecorationStyle::None`] whenever the
    /// client prefers CSD.
    AllowCsd,
}

/// Configurable CSD/SSD negotiation policy wrapper around [`SsdNegotiationMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SsdNegotiationPolicy {
    /// Active negotiation mode.
    pub mode: SsdNegotiationMode,
}

impl SsdNegotiationPolicy {
    /// Creates a new negotiation policy with the given [`SsdNegotiationMode`].
    #[must_use]
    pub const fn new(mode: SsdNegotiationMode) -> Self {
        Self { mode }
    }

    /// Resolves the effective [`DecorationStyle`] for a window using [`negotiate_decoration_style`].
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

/// Resolves the effective [`DecorationStyle`] from the compositor negotiation policy, the layout's
/// requested decoration style, the client's CSD preference, and fullscreen state.
///
/// Fullscreen windows always resolve to [`DecorationStyle::None`] so unobstructed fullscreen
/// clients remain eligible for Direct Scanout and display zero chrome.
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

/// Frame insets (in logical pixels) reserved by server-side decorations around client content.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SsdInsets {
    /// Top inset in logical pixels (border + optional titlebar or tab strip).
    pub top: f32,
    /// Right border inset in logical pixels.
    pub right: f32,
    /// Bottom border inset in logical pixels.
    pub bottom: f32,
    /// Left border inset in logical pixels.
    pub left: f32,
}

impl SsdInsets {
    /// Zero insets on all four sides (used for [`DecorationStyle::None`]).
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    /// Creates symmetric insets of `px` logical pixels on all four sides.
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

    /// Returns `true` when all four insets are zero.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.top == 0.0 && self.right == 0.0 && self.bottom == 0.0 && self.left == 0.0
    }

    /// Total horizontal chrome thickness (`left + right`).
    #[must_use]
    pub fn horizontal(&self) -> f32 {
        self.left + self.right
    }

    /// Total vertical chrome thickness (`top + bottom`).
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

    /// Computes the inner client content rectangle inside `outer`, clamping dimensions to `>= 0.0`.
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

    /// Expands a client `content` rectangle outward by these insets to produce the outer decorated
    /// frame rectangle.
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
}

/// Visual interaction state of a decorated window driving border width and semantic color accents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SsdWindowState {
    /// Unfocused idle window (`1px` subtle border).
    #[default]
    Normal,
    /// Keyboard-focused active window (`2px` accent border).
    Focused,
    /// Actively moved or resized window (`2px` warning/grab accent border).
    Grabbed,
    /// Hovered tiled drop-target slot during an interactive move (`2px` success highlight border).
    DropTarget,
}

impl SsdWindowState {
    /// Returns `true` for elevated interaction states (`Focused`, `Grabbed`, `DropTarget`).
    #[must_use]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Normal)
    }
}

/// Metadata describing a single tab entry inside a [`DecorationStyle::TabStrip`] container header.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SsdTabItem {
    /// Managed window identifier represented by this tab.
    pub window_id: WindowId,
    /// Display title rendered inside the tab pill.
    pub title: String,
    /// Application identifier used to resolve a semantic Lucide icon.
    pub app_id: String,
    /// Whether this tab is currently visible/selected in the tabbed container.
    pub active: bool,
    /// Whether this tab's window currently owns keyboard focus.
    pub focused: bool,
}

/// Complete per-window decoration input passed to hit-testing and the CPU-only Rune SSD builder.
#[derive(Debug, Clone, PartialEq)]
pub struct SsdWindowSpec {
    /// Unique managed window identifier.
    pub window_id: WindowId,
    /// Window title text (falls back to `app_id` or `"Window"` when blank).
    pub title: String,
    /// Desktop/Wayland application ID for semantic icon lookup.
    pub app_id: String,
    /// Effective decoration style (post-negotiation).
    pub style: DecorationStyle,
    /// Active focus / grab / drop-target state.
    pub state: SsdWindowState,
    /// Whether the window is currently floating rather than tiled.
    pub is_floating: bool,
    /// Whether the window is currently maximized.
    pub is_maximized: bool,
    /// Live visual [`WindowPose`] (outer frame rect, scale, anchor, rotation, z-index, opacity).
    pub pose: WindowPose,
    /// Ordered tabs when [`Self::style`] is [`DecorationStyle::TabStrip`].
    pub tabs: Vec<SsdTabItem>,
    /// Currently hovered SSD hit-zone (if pointer is over this window's chrome).
    pub hovered_zone: Option<SsdHitZone>,
}

/// Resolved SSD chrome geometry metrics derived deterministically from [`SemanticTokens`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SsdMetrics {
    /// Floating titlebar strip height in logical pixels (excluding outer border).
    pub titlebar_height: f32,
    /// Tabbed container strip height in logical pixels (excluding outer border).
    pub tab_strip_height: f32,
    /// Unfocused border thickness in logical pixels (`1.0`).
    pub border_width_unfocused: f32,
    /// Focused / grabbed / drop-target border thickness in logical pixels (`2.0`).
    pub border_width_focused: f32,
    /// Ergonomic outer edge resize grab band for floating windows in logical pixels.
    pub resize_handle_thickness: f32,
    /// Square icon button side length in floating titlebars.
    pub button_size: f32,
    /// Horizontal spacing between adjacent titlebar buttons.
    pub button_gap: f32,
    /// Horizontal inner padding on titlebars and tab strips.
    pub header_padding_x: f32,
    /// Horizontal gap between adjacent tab pills.
    pub tab_gap: f32,
    /// Square close icon button side length inside each tab pill.
    pub tab_close_size: f32,
    /// Scaled outer frame corner radius (`tokens.scaled_radius(outer_base)`).
    pub outer_radius: f32,
    /// Concentric inner content radius when unfocused (`max(0, outer_radius - border_unfocused)`).
    pub inner_radius_unfocused: f32,
    /// Concentric inner content radius when focused/active (`max(0, outer_radius - border_focused)`).
    pub inner_radius_focused: f32,
    /// Scaled corner radius for titlebar buttons and tab pills.
    pub button_radius: f32,
}

impl SsdMetrics {
    /// Computes [`SsdMetrics`] from [`SemanticTokens`], honoring parametric `0–200%` roundness
    /// and concentric inner corner radius math.
    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens) -> Self {
        let space = tokens.space.normalized();
        let base_radius = if tokens.base_radius.is_finite() {
            tokens.base_radius.clamp(0.0, 32.0)
        } else {
            4.0
        };
        let titlebar_height = space.bar_height.clamp(24.0, 44.0);
        let tab_strip_height = (space.bar_height - 2.0).clamp(22.0, 40.0);
        let border_width_unfocused = DEFAULT_UNFOCUSED_BORDER_PX;
        let border_width_focused = DEFAULT_FOCUSED_BORDER_PX;
        let resize_handle_thickness = DEFAULT_RESIZE_HANDLE_PX;

        let button_gap = space.xs.clamp(2.0, 8.0);
        let header_padding_x = space.sm.clamp(4.0, 16.0);
        let button_size = (titlebar_height - space.xs * 2.0).clamp(18.0, 28.0);
        let tab_gap = space.xs.clamp(2.0, 8.0);
        let tab_close_size = (tab_strip_height - space.xs * 2.5).clamp(14.0, 22.0);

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

    /// Returns the border thickness in logical pixels for `state`.
    #[must_use]
    pub const fn border_width(&self, state: SsdWindowState) -> f32 {
        match state {
            SsdWindowState::Normal => self.border_width_unfocused,
            SsdWindowState::Focused | SsdWindowState::Grabbed | SsdWindowState::DropTarget => {
                self.border_width_focused
            }
        }
    }

    /// Returns the concentric inner content corner radius for `(style, state)`.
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

    /// Computes [`SsdInsets`] for `(style, state)`.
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
}

/// Convenience helper computing [`SsdInsets`] directly from `(style, state, tokens)`.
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
        assert_eq!(
            negotiate_decoration_style(
                SsdNegotiationMode::PreferSsd,
                DecorationStyle::FloatingTitlebar,
                true,
                false
            ),
            DecorationStyle::TilingBorder
        );
        assert_eq!(
            negotiate_decoration_style(
                SsdNegotiationMode::PreferSsd,
                DecorationStyle::TabStrip,
                true,
                false
            ),
            DecorationStyle::TabStrip
        );
        assert_eq!(
            negotiate_decoration_style(
                SsdNegotiationMode::PreferSsd,
                DecorationStyle::TilingBorder,
                true,
                false
            ),
            DecorationStyle::TilingBorder
        );
        assert_eq!(
            negotiate_decoration_style(
                SsdNegotiationMode::PreferSsd,
                DecorationStyle::None,
                true,
                false
            ),
            DecorationStyle::None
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
        assert_eq!(tab_insets.top, 2.0 + metrics.tab_strip_height);
        assert_eq!(tab_insets.left, 2.0);
        assert_eq!(tab_insets.right, 2.0);
        assert_eq!(tab_insets.bottom, 2.0);

        // FloatingTitlebar: border + titlebar_height on top, border on left/right/bottom.
        let float_insets = compute_ssd_insets(
            DecorationStyle::FloatingTitlebar,
            SsdWindowState::Normal,
            &tokens,
        );
        assert_eq!(float_insets.top, 1.0 + metrics.titlebar_height);
        assert_eq!(float_insets.left, 1.0);
        assert_eq!(float_insets.right, 1.0);
        assert_eq!(float_insets.bottom, 1.0);
        assert_eq!(float_insets.horizontal(), 2.0);
        assert_eq!(float_insets.vertical(), 2.0 + metrics.titlebar_height);

        // content_rect <-> outer_rect round-trip.
        let outer = Rect::new(40.0, 60.0, 800.0, 600.0);
        let content = float_insets.content_rect(outer);
        assert_eq!(content.x, 41.0);
        assert_eq!(content.y, 60.0 + float_insets.top);
        assert_eq!(content.width, 798.0);
        assert_eq!(content.height, 600.0 - float_insets.top - 1.0);
        assert_eq!(float_insets.outer_rect(content), outer);

        // Tiny outer rect clamps inner content safely to 0.0 instead of going negative.
        let tiny = float_insets.content_rect(Rect::new(0.0, 0.0, 1.0, 10.0));
        assert_eq!(tiny.width, 0.0);
        assert_eq!(tiny.height, 0.0);
    }

    #[test]
    fn concentric_roundness_scales_cleanly_at_0_100_and_200_percent() {
        let mut tokens_0 = SemanticTokens::dark_default();
        tokens_0.roundness = SemanticTokens::roundness_from_percent(0);
        let m0 = SsdMetrics::from_tokens(&tokens_0);
        assert_eq!(m0.outer_radius, 0.0);
        assert_eq!(m0.inner_radius_unfocused, 0.0);
        assert_eq!(m0.inner_radius_focused, 0.0);
        assert_eq!(m0.button_radius, 0.0);
        assert_eq!(
            m0.content_radius(DecorationStyle::FloatingTitlebar, SsdWindowState::Focused),
            0.0
        );

        let mut tokens_100 = SemanticTokens::dark_default();
        tokens_100.roundness = SemanticTokens::roundness_from_percent(100);
        let m100 = SsdMetrics::from_tokens(&tokens_100);
        assert_eq!(m100.outer_radius, 8.0);
        assert_eq!(m100.inner_radius_unfocused, 7.0);
        assert_eq!(m100.inner_radius_focused, 6.0);
        assert_eq!(m100.button_radius, 4.0);
        assert_eq!(
            m100.content_radius(DecorationStyle::TilingBorder, SsdWindowState::Normal),
            7.0
        );
        assert_eq!(
            m100.content_radius(DecorationStyle::TilingBorder, SsdWindowState::Focused),
            6.0
        );
        assert_eq!(
            m100.content_radius(DecorationStyle::None, SsdWindowState::Focused),
            8.0
        );

        let mut tokens_200 = SemanticTokens::dark_default();
        tokens_200.roundness = SemanticTokens::roundness_from_percent(200);
        let m200 = SsdMetrics::from_tokens(&tokens_200);
        assert_eq!(m200.outer_radius, 16.0);
        assert_eq!(m200.inner_radius_unfocused, 15.0);
        assert_eq!(m200.inner_radius_focused, 14.0);
        assert_eq!(m200.button_radius, 8.0);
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

    #[test]
    fn from_tokens_matches_normalized_bit_for_bit_for_edge_and_non_finite_values() {
        for raw in &metric_edge_cases() {
            let direct = SsdMetrics::from_tokens(raw);
            let normalized = SsdMetrics::from_tokens(&raw.clone().normalized());
            assert_eq!(
                direct.titlebar_height.to_bits(),
                normalized.titlebar_height.to_bits()
            );
            assert_eq!(
                direct.tab_strip_height.to_bits(),
                normalized.tab_strip_height.to_bits()
            );
            assert_eq!(
                direct.border_width_unfocused.to_bits(),
                normalized.border_width_unfocused.to_bits()
            );
            assert_eq!(
                direct.border_width_focused.to_bits(),
                normalized.border_width_focused.to_bits()
            );
            assert_eq!(
                direct.resize_handle_thickness.to_bits(),
                normalized.resize_handle_thickness.to_bits()
            );
            assert_eq!(
                direct.button_size.to_bits(),
                normalized.button_size.to_bits()
            );
            assert_eq!(direct.button_gap.to_bits(), normalized.button_gap.to_bits());
            assert_eq!(
                direct.header_padding_x.to_bits(),
                normalized.header_padding_x.to_bits()
            );
            assert_eq!(direct.tab_gap.to_bits(), normalized.tab_gap.to_bits());
            assert_eq!(
                direct.tab_close_size.to_bits(),
                normalized.tab_close_size.to_bits()
            );
            assert_eq!(
                direct.outer_radius.to_bits(),
                normalized.outer_radius.to_bits()
            );
            assert_eq!(
                direct.inner_radius_unfocused.to_bits(),
                normalized.inner_radius_unfocused.to_bits()
            );
            assert_eq!(
                direct.inner_radius_focused.to_bits(),
                normalized.inner_radius_focused.to_bits()
            );
            assert_eq!(
                direct.button_radius.to_bits(),
                normalized.button_radius.to_bits()
            );
        }
    }
}
