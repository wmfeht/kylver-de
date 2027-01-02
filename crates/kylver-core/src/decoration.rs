// SPDX-License-Identifier: MIT

use kylver_tokens::Rgba;

use crate::{ChromeMode, TabPosition, TabStripSpec, WindowId};

pub const MAX_CHROME_RULES: usize = 64;
pub const MAX_TITLEBAR_BUTTONS: usize = 6;
pub const MIN_CHROME_HEIGHT_PX: f32 = 24.0;
pub const MAX_CHROME_HEIGHT_PX: f32 = 64.0;
pub const MAX_CHROME_PADDING_PX: f32 = 32.0;
pub const MAX_CHROME_GAP_PX: f32 = 24.0;
pub const MIN_BUTTON_SIZE_PX: f32 = 16.0;
pub const MAX_BUTTON_SIZE_PX: f32 = 40.0;
pub const MIN_TAB_INDICATOR_PX: f32 = 1.0;
pub const MAX_TAB_INDICATOR_PX: f32 = 6.0;
pub const MIN_COMPACT_INDICATOR_PX: u32 = 2;
pub const MAX_COMPACT_INDICATOR_PX: u32 = 8;
pub const MAX_DECORATION_GRADIENT_STOPS: usize = 8;
pub const PLASMA_EFFECT_MARK_BASE: u32 = 0x1000;

#[derive(Debug, Clone, PartialEq)]
pub enum ColorRef {
    Token {
        name: String,
        alpha: Option<f32>,
        lighten: f32,
    },
    Rgba(Rgba),
}

impl ColorRef {
    #[must_use]
    pub fn token(name: impl Into<String>) -> Self {
        Self::Token {
            name: name.into(),
            alpha: None,
            lighten: 0.0,
        }
    }

    #[must_use]
    pub fn token_alpha(name: impl Into<String>, alpha: f32) -> Self {
        Self::Token {
            name: name.into(),
            alpha: Some(clamp_finite(alpha, 0.0, 1.0, 1.0)),
            lighten: 0.0,
        }
    }

    #[must_use]
    pub const fn rgba(color: Rgba) -> Self {
        Self::Rgba(color)
    }

    #[must_use]
    pub fn sanitized(self) -> Self {
        match self {
            Self::Token {
                name,
                alpha,
                lighten,
            } => Self::Token {
                name: name.trim().to_owned(),
                alpha: alpha.map(|a| clamp_finite(a, 0.0, 1.0, 1.0)),
                lighten: clamp_finite(lighten, -0.5, 0.5, 0.0),
            },
            Self::Rgba(c) => Self::Rgba(Rgba {
                r: clamp_finite(c.r, 0.0, 1.0, 0.0),
                g: clamp_finite(c.g, 0.0, 1.0, 0.0),
                b: clamp_finite(c.b, 0.0, 1.0, 0.0),
                a: clamp_finite(c.a, 0.0, 1.0, 1.0),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TitlebarAlign {
    #[default]
    Left,
    Center,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ButtonSide {
    Left,
    #[default]
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TitlebarButton {
    Close,
    Maximize,
    Minimize,
    Pin,
    Icon,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ButtonStyle {
    #[default]
    Icons,
    Dots,
    Pills,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum ChromeBackground {
    #[default]
    Bar,
    Raised,
    Base,
    Transparent,
    Color(ColorRef),
}

impl ChromeBackground {
    #[must_use]
    pub fn sanitized(self) -> Self {
        match self {
            Self::Color(c) => Self::Color(c.sanitized()),
            other => other,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ChromeDivider {
    #[default]
    Subtle,
    Base,
    Accent,
    None,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TabStyle {
    #[default]
    Pills,
    Folders,
    Underline,
    Compact,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TabCloseVisibility {
    #[default]
    Always,
    Active,
    Hover,
    Never,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TabTruncation {
    #[default]
    Ellipsis,
    Clip,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TitlebarRecipe {
    pub enabled: bool,
    pub height: Option<f32>,
    pub padding_x: Option<f32>,
    pub title_align: TitlebarAlign,
    pub button_side: ButtonSide,
    pub buttons: Vec<TitlebarButton>,
    pub button_style: ButtonStyle,
    pub button_size: Option<f32>,
    pub button_gap: Option<f32>,
    pub background: ChromeBackground,
    pub divider: ChromeDivider,
    pub show_icon: bool,
    pub show_focus_dot: bool,
    pub show_title: bool,
}

impl Default for TitlebarRecipe {
    fn default() -> Self {
        Self {
            enabled: true,
            height: None,
            padding_x: None,
            title_align: TitlebarAlign::Left,
            button_side: ButtonSide::Right,
            buttons: vec![
                TitlebarButton::Pin,
                TitlebarButton::Minimize,
                TitlebarButton::Maximize,
                TitlebarButton::Close,
            ],
            button_style: ButtonStyle::Icons,
            button_size: None,
            button_gap: None,
            background: ChromeBackground::Bar,
            divider: ChromeDivider::Subtle,
            show_icon: true,
            show_focus_dot: true,
            show_title: true,
        }
    }
}

impl TitlebarRecipe {
    pub fn apply_patch(&mut self, patch: &TitlebarPatch) {
        if let Some(v) = patch.enabled {
            self.enabled = v;
        }
        if let Some(v) = patch.height {
            self.height = Some(v);
        }
        if let Some(v) = patch.padding_x {
            self.padding_x = Some(v);
        }
        if let Some(v) = patch.title_align {
            self.title_align = v;
        }
        if let Some(v) = patch.button_side {
            self.button_side = v;
        }
        if let Some(buttons) = &patch.buttons {
            self.buttons.clone_from(buttons);
        }
        if let Some(v) = patch.button_style {
            self.button_style = v;
        }
        if let Some(v) = patch.button_size {
            self.button_size = Some(v);
        }
        if let Some(v) = patch.button_gap {
            self.button_gap = Some(v);
        }
        if let Some(bg) = &patch.background {
            self.background = bg.clone();
        }
        if let Some(v) = patch.divider {
            self.divider = v;
        }
        if let Some(v) = patch.show_icon {
            self.show_icon = v;
        }
        if let Some(v) = patch.show_focus_dot {
            self.show_focus_dot = v;
        }
        if let Some(v) = patch.show_title {
            self.show_title = v;
        }
    }

    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.height = self
            .height
            .map(|h| clamp_finite(h, MIN_CHROME_HEIGHT_PX, MAX_CHROME_HEIGHT_PX, 41.0));
        self.padding_x = self
            .padding_x
            .map(|p| clamp_finite(p, 0.0, MAX_CHROME_PADDING_PX, 8.0));
        self.buttons.truncate(MAX_TITLEBAR_BUTTONS);
        self.button_size = self
            .button_size
            .map(|s| clamp_finite(s, MIN_BUTTON_SIZE_PX, MAX_BUTTON_SIZE_PX, 32.0));
        self.button_gap = self
            .button_gap
            .map(|g| clamp_finite(g, 0.0, MAX_CHROME_GAP_PX, 4.0));
        self.background = self.background.sanitized();
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TitlebarPatch {
    pub enabled: Option<bool>,
    pub height: Option<f32>,
    pub padding_x: Option<f32>,
    pub title_align: Option<TitlebarAlign>,
    pub button_side: Option<ButtonSide>,
    pub buttons: Option<Vec<TitlebarButton>>,
    pub button_style: Option<ButtonStyle>,
    pub button_size: Option<f32>,
    pub button_gap: Option<f32>,
    pub background: Option<ChromeBackground>,
    pub divider: Option<ChromeDivider>,
    pub show_icon: Option<bool>,
    pub show_focus_dot: Option<bool>,
    pub show_title: Option<bool>,
}

impl TitlebarPatch {
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.height = self
            .height
            .map(|h| clamp_finite(h, MIN_CHROME_HEIGHT_PX, MAX_CHROME_HEIGHT_PX, 41.0));
        self.padding_x = self
            .padding_x
            .map(|p| clamp_finite(p, 0.0, MAX_CHROME_PADDING_PX, 8.0));
        if let Some(ref mut buttons) = self.buttons {
            buttons.truncate(MAX_TITLEBAR_BUTTONS);
        }
        self.button_size = self
            .button_size
            .map(|s| clamp_finite(s, MIN_BUTTON_SIZE_PX, MAX_BUTTON_SIZE_PX, 32.0));
        self.button_gap = self
            .button_gap
            .map(|g| clamp_finite(g, 0.0, MAX_CHROME_GAP_PX, 4.0));
        self.background = self.background.map(ChromeBackground::sanitized);
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TabStripRecipe {
    pub enabled: bool,
    pub height: Option<f32>,
    pub padding_x: Option<f32>,
    pub padding_y: Option<f32>,
    pub gap: Option<f32>,
    pub style: TabStyle,
    pub close_visibility: TabCloseVisibility,
    pub close_size: Option<f32>,
    pub indicator_height: f32,
    pub compact_indicator_thickness: u32,
    pub background: ChromeBackground,
    pub divider: ChromeDivider,
    pub active_background: Option<ColorRef>,
    pub active_indicator: Option<ColorRef>,
    pub urgent_indicator: Option<ColorRef>,
    pub hover_background: Option<ColorRef>,
    pub show_icon: bool,
    pub show_title: bool,
    pub truncate: TabTruncation,
}

impl Default for TabStripRecipe {
    fn default() -> Self {
        Self {
            enabled: true,
            height: None,
            padding_x: None,
            padding_y: None,
            gap: None,
            style: TabStyle::Pills,
            close_visibility: TabCloseVisibility::Always,
            close_size: None,
            indicator_height: 2.0,
            compact_indicator_thickness: 4,
            background: ChromeBackground::Bar,
            divider: ChromeDivider::Subtle,
            active_background: None,
            active_indicator: None,
            urgent_indicator: None,
            hover_background: None,
            show_icon: true,
            show_title: true,
            truncate: TabTruncation::Ellipsis,
        }
    }
}

impl TabStripRecipe {
    pub fn apply_patch(&mut self, patch: &TabStripPatch) {
        self.apply_geometry_patch(patch);
        self.apply_style_patch(patch);
        self.apply_color_patch(patch);
    }

    fn apply_geometry_patch(&mut self, patch: &TabStripPatch) {
        if let Some(v) = patch.enabled {
            self.enabled = v;
        }
        if let Some(v) = patch.height {
            self.height = Some(v);
        }
        if let Some(v) = patch.padding_x {
            self.padding_x = Some(v);
        }
        if let Some(v) = patch.padding_y {
            self.padding_y = Some(v);
        }
        if let Some(v) = patch.gap {
            self.gap = Some(v);
        }
        if let Some(v) = patch.close_size {
            self.close_size = Some(v);
        }
        if let Some(v) = patch.indicator_height {
            self.indicator_height = v;
        }
        if let Some(v) = patch.compact_indicator_thickness {
            self.compact_indicator_thickness = v;
        }
    }

    fn apply_style_patch(&mut self, patch: &TabStripPatch) {
        if let Some(v) = patch.style {
            self.style = v;
        }
        if let Some(v) = patch.close_visibility {
            self.close_visibility = v;
        }
        if let Some(v) = patch.divider {
            self.divider = v;
        }
        if let Some(v) = patch.show_icon {
            self.show_icon = v;
        }
        if let Some(v) = patch.show_title {
            self.show_title = v;
        }
        if let Some(v) = patch.truncate {
            self.truncate = v;
        }
    }

    fn apply_color_patch(&mut self, patch: &TabStripPatch) {
        if let Some(bg) = &patch.background {
            self.background = bg.clone();
        }
        if let Some(c) = &patch.active_background {
            self.active_background = Some(c.clone());
        }
        if let Some(c) = &patch.active_indicator {
            self.active_indicator = Some(c.clone());
        }
        if let Some(c) = &patch.urgent_indicator {
            self.urgent_indicator = Some(c.clone());
        }
        if let Some(c) = &patch.hover_background {
            self.hover_background = Some(c.clone());
        }
    }

    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.height = self
            .height
            .map(|h| clamp_finite(h, MIN_CHROME_HEIGHT_PX, MAX_CHROME_HEIGHT_PX, 41.0));
        self.padding_x = self
            .padding_x
            .map(|p| clamp_finite(p, 0.0, MAX_CHROME_PADDING_PX, 8.0));
        self.padding_y = self
            .padding_y
            .map(|p| clamp_finite(p, 0.0, MAX_CHROME_PADDING_PX * 0.5, 2.0));
        self.gap = self
            .gap
            .map(|g| clamp_finite(g, 0.0, MAX_CHROME_GAP_PX, 4.0));
        self.close_size = self
            .close_size
            .map(|s| clamp_finite(s, MIN_BUTTON_SIZE_PX, MAX_BUTTON_SIZE_PX, 32.0));
        self.indicator_height = clamp_finite(
            self.indicator_height,
            MIN_TAB_INDICATOR_PX,
            MAX_TAB_INDICATOR_PX,
            2.0,
        );
        self.compact_indicator_thickness = self
            .compact_indicator_thickness
            .clamp(MIN_COMPACT_INDICATOR_PX, MAX_COMPACT_INDICATOR_PX);
        self.background = self.background.sanitized();
        self.active_background = self.active_background.map(ColorRef::sanitized);
        self.active_indicator = self.active_indicator.map(ColorRef::sanitized);
        self.urgent_indicator = self.urgent_indicator.map(ColorRef::sanitized);
        self.hover_background = self.hover_background.map(ColorRef::sanitized);
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TabStripPatch {
    pub enabled: Option<bool>,
    pub height: Option<f32>,
    pub padding_x: Option<f32>,
    pub padding_y: Option<f32>,
    pub gap: Option<f32>,
    pub style: Option<TabStyle>,
    pub close_visibility: Option<TabCloseVisibility>,
    pub close_size: Option<f32>,
    pub indicator_height: Option<f32>,
    pub compact_indicator_thickness: Option<u32>,
    pub background: Option<ChromeBackground>,
    pub divider: Option<ChromeDivider>,
    pub active_background: Option<ColorRef>,
    pub active_indicator: Option<ColorRef>,
    pub urgent_indicator: Option<ColorRef>,
    pub hover_background: Option<ColorRef>,
    pub show_icon: Option<bool>,
    pub show_title: Option<bool>,
    pub truncate: Option<TabTruncation>,
}

impl TabStripPatch {
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.height = self
            .height
            .map(|h| clamp_finite(h, MIN_CHROME_HEIGHT_PX, MAX_CHROME_HEIGHT_PX, 41.0));
        self.padding_x = self
            .padding_x
            .map(|p| clamp_finite(p, 0.0, MAX_CHROME_PADDING_PX, 8.0));
        self.padding_y = self
            .padding_y
            .map(|p| clamp_finite(p, 0.0, MAX_CHROME_PADDING_PX * 0.5, 2.0));
        self.gap = self
            .gap
            .map(|g| clamp_finite(g, 0.0, MAX_CHROME_GAP_PX, 4.0));
        self.close_size = self
            .close_size
            .map(|s| clamp_finite(s, MIN_BUTTON_SIZE_PX, MAX_BUTTON_SIZE_PX, 32.0));
        self.indicator_height = self
            .indicator_height
            .map(|h| clamp_finite(h, MIN_TAB_INDICATOR_PX, MAX_TAB_INDICATOR_PX, 2.0));
        self.compact_indicator_thickness = self
            .compact_indicator_thickness
            .map(|t| t.clamp(MIN_COMPACT_INDICATOR_PX, MAX_COMPACT_INDICATOR_PX));
        self.background = self.background.map(ChromeBackground::sanitized);
        self.active_background = self.active_background.map(ColorRef::sanitized);
        self.active_indicator = self.active_indicator.map(ColorRef::sanitized);
        self.urgent_indicator = self.urgent_indicator.map(ColorRef::sanitized);
        self.hover_background = self.hover_background.map(ColorRef::sanitized);
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChromeSpec {
    pub titlebar: TitlebarRecipe,
    pub tab_strip: TabStripRecipe,
}

impl ChromeSpec {
    pub fn apply_patch(&mut self, patch: &ChromePatch) {
        if let Some(titlebar) = &patch.titlebar {
            self.titlebar.apply_patch(titlebar);
        }
        if let Some(tab_strip) = &patch.tab_strip {
            self.tab_strip.apply_patch(tab_strip);
        }
    }

    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.titlebar = self.titlebar.sanitized();
        self.tab_strip = self.tab_strip.sanitized();
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChromePatch {
    pub titlebar: Option<TitlebarPatch>,
    pub tab_strip: Option<TabStripPatch>,
}

impl ChromePatch {
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.titlebar = self.titlebar.map(TitlebarPatch::sanitized);
        self.tab_strip = self.tab_strip.map(TabStripPatch::sanitized);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringMatcher {
    pattern: String,
    has_wildcard: bool,
}

impl StringMatcher {
    #[must_use]
    pub fn new(pattern: impl Into<String>) -> Self {
        let pattern = pattern.into();
        let has_wildcard = pattern.contains('*');
        Self {
            pattern,
            has_wildcard,
        }
    }

    #[must_use]
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    #[must_use]
    pub fn matches(&self, candidate: &str) -> bool {
        if !self.has_wildcard {
            return candidate.eq_ignore_ascii_case(&self.pattern);
        }
        wildcard_match_ascii_icase(&self.pattern, candidate)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RulePredicate {
    pub focused: Option<bool>,
    pub moving: Option<bool>,
    pub grabbed: Option<bool>,
    pub drop_target: Option<bool>,
    pub floating: Option<bool>,
    pub tiled: Option<bool>,
    pub fullscreen: Option<bool>,
    pub urgent: Option<bool>,
    pub solo: Option<bool>,
    pub xwayland: Option<bool>,
    pub is_light: Option<bool>,
    pub chrome_modes: Option<Vec<ChromeMode>>,
    pub layout_ids: Option<Vec<StringMatcher>>,
    pub app_ids: Option<Vec<StringMatcher>>,
    pub titles: Option<Vec<StringMatcher>>,
    pub workspaces: Option<Vec<u32>>,
}

impl RulePredicate {
    #[must_use]
    pub fn matches(&self, ctx: &WindowDecorationContext<'_>) -> bool {
        self.matches_interaction(ctx)
            && self.matches_placement(ctx)
            && self.matches_window_state(ctx)
            && self.matches_selectors(ctx)
    }

    fn matches_interaction(&self, ctx: &WindowDecorationContext<'_>) -> bool {
        self.focused.is_none_or(|v| v == ctx.focused)
            && self.moving.is_none_or(|v| v == ctx.moving)
            && self.grabbed.is_none_or(|v| v == ctx.grabbed)
            && self.drop_target.is_none_or(|v| v == ctx.drop_target)
    }

    fn matches_placement(&self, ctx: &WindowDecorationContext<'_>) -> bool {
        if self.floating.is_some_and(|v| v != ctx.floating) {
            return false;
        }
        let is_tiled = !ctx.floating && !ctx.fullscreen;
        self.tiled.is_none_or(|v| v == is_tiled)
            && self.fullscreen.is_none_or(|v| v == ctx.fullscreen)
    }

    fn matches_window_state(&self, ctx: &WindowDecorationContext<'_>) -> bool {
        if self.urgent.is_some_and(|v| v != ctx.urgent) {
            return false;
        }
        let is_solo = ctx.window_count == 1;
        self.solo.is_none_or(|v| v == is_solo)
            && self.xwayland.is_none_or(|v| v == ctx.xwayland)
            && self.is_light.is_none_or(|v| v == ctx.is_light)
    }

    fn matches_selectors(&self, ctx: &WindowDecorationContext<'_>) -> bool {
        if let Some(modes) = &self.chrome_modes
            && !modes.contains(&ctx.chrome_mode)
        {
            return false;
        }
        let accepts = |patterns: Option<&[StringMatcher]>, value: &str| {
            patterns.is_none_or(|list| list.iter().any(|m| m.matches(value)))
        };
        accepts(self.layout_ids.as_deref(), ctx.layout_id)
            && accepts(self.app_ids.as_deref(), ctx.app_id)
            && accepts(self.titles.as_deref(), ctx.title)
            && self
                .workspaces
                .as_ref()
                .is_none_or(|ids| ids.contains(&ctx.workspace))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChromeRule {
    pub when: RulePredicate,
    pub patch: ChromePatch,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompiledChromeSet {
    pub base: ChromeSpec,
    pub rules: Vec<ChromeRule>,
}

impl Default for CompiledChromeSet {
    fn default() -> Self {
        Self::builtin_default()
    }
}

impl CompiledChromeSet {
    #[must_use]
    pub fn evaluate(&self, ctx: &WindowDecorationContext<'_>) -> ChromeSpec {
        let mut spec = self.base.clone();
        for rule in &self.rules {
            if rule.when.matches(ctx) {
                spec.apply_patch(&rule.patch);
            }
        }
        spec.sanitized()
    }

    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.base = self.base.sanitized();
        self.rules.truncate(MAX_CHROME_RULES);
        for rule in &mut self.rules {
            rule.patch = rule.patch.clone().sanitized();
        }
        self
    }

    #[must_use]
    pub fn builtin_default() -> Self {
        Self {
            base: ChromeSpec::default(),
            rules: vec![
                ChromeRule {
                    when: RulePredicate {
                        focused: Some(false),
                        ..RulePredicate::default()
                    },
                    patch: ChromePatch {
                        titlebar: Some(TitlebarPatch {
                            background: Some(ChromeBackground::Raised),
                            ..TitlebarPatch::default()
                        }),
                        tab_strip: None,
                    },
                },
                ChromeRule {
                    when: RulePredicate {
                        urgent: Some(true),
                        ..RulePredicate::default()
                    },
                    patch: ChromePatch {
                        titlebar: Some(TitlebarPatch {
                            divider: Some(ChromeDivider::Accent),
                            ..TitlebarPatch::default()
                        }),
                        tab_strip: Some(TabStripPatch {
                            divider: Some(ChromeDivider::Accent),
                            urgent_indicator: Some(ColorRef::token("border.danger")),
                            ..TabStripPatch::default()
                        }),
                    },
                },
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowDecorationContext<'a> {
    pub window_id: WindowId,
    pub focused: bool,
    pub moving: bool,
    pub grabbed: bool,
    pub drop_target: bool,
    pub floating: bool,
    pub fullscreen: bool,
    pub urgent: bool,
    pub xwayland: bool,
    pub is_light: bool,
    pub chrome_mode: ChromeMode,
    pub layout_id: &'a str,
    pub workspace: u32,
    pub window_count: usize,
    pub app_id: &'a str,
    pub title: &'a str,
    pub in_overview: bool,
    pub overview_selected: bool,
    pub overview_hovered: bool,
    pub scale: f32,
    pub tab_strip: Option<&'a TabStripSpec>,
}

impl Default for WindowDecorationContext<'_> {
    fn default() -> Self {
        Self {
            window_id: WindowId(0),
            focused: false,
            moving: false,
            grabbed: false,
            drop_target: false,
            floating: false,
            fullscreen: false,
            urgent: false,
            xwayland: false,
            is_light: false,
            chrome_mode: ChromeMode::None,
            layout_id: crate::DEFAULT_LAYOUT_ID,
            workspace: 1,
            window_count: 1,
            app_id: "",
            title: "",
            in_overview: false,
            overview_selected: false,
            overview_hovered: false,
            scale: 1.0,
            tab_strip: None,
        }
    }
}

impl WindowDecorationContext<'_> {
    fn state_flags(&self) -> u64 {
        u64::from(self.focused)
            | (u64::from(self.grabbed) << 1)
            | (u64::from(self.drop_target) << 2)
            | (u64::from(self.floating) << 3)
            | (u64::from(self.fullscreen) << 4)
            | (u64::from(self.urgent) << 5)
            | (u64::from(self.xwayland) << 6)
            | (u64::from(self.is_light) << 7)
            | (u64::from(self.window_count == 1) << 8)
            | (u64::from(self.in_overview) << 9)
            | (u64::from(self.overview_selected) << 10)
            | (u64::from(self.overview_hovered) << 11)
            | (u64::from(self.moving) << 12)
    }

    #[must_use]
    pub fn state_fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mix_u64 = |h: &mut u64, v: u64| {
            for b in v.to_le_bytes() {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        let mix_str = |h: &mut u64, s: &str| {
            mix_u64(h, s.len() as u64);
            for &b in s.as_bytes() {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };

        mix_u64(&mut h, self.window_id.0);
        mix_u64(&mut h, self.state_flags());
        mix_u64(
            &mut h,
            match self.chrome_mode {
                ChromeMode::None => 0,
                ChromeMode::Titlebar => 1,
                ChromeMode::TabStrip => 2,
            },
        );
        mix_u64(&mut h, u64::from(self.workspace));
        mix_u64(&mut h, self.window_count as u64);
        let quantized_scale = if self.scale.is_finite() {
            (self.scale.clamp(0.0, 10.0) * 1000.0).round() as u64
        } else {
            1000
        };
        mix_u64(&mut h, quantized_scale);
        if let Some(strip) = self.tab_strip {
            mix_u64(&mut h, 1);
            mix_u64(
                &mut h,
                match strip.position {
                    TabPosition::Left => 0,
                    TabPosition::Right => 1,
                    TabPosition::Top => 2,
                    TabPosition::Bottom => 3,
                },
            );
            mix_u64(&mut h, u64::from(strip.place_within_column));
            mix_u64(&mut h, strip.tabs.len() as u64);
            for tab in &strip.tabs {
                mix_u64(&mut h, tab.id.0);
                mix_u64(&mut h, u64::from(tab.active) | (u64::from(tab.urgent) << 1));
            }
        } else {
            mix_u64(&mut h, 0);
        }
        mix_str(&mut h, self.layout_id);
        mix_str(&mut h, self.app_id);
        mix_str(&mut h, self.title);
        h
    }
}

pub trait ChromeProvider {
    fn resolve(&self, ctx: &WindowDecorationContext<'_>) -> ChromeSpec;
}

impl ChromeProvider for CompiledChromeSet {
    fn resolve(&self, ctx: &WindowDecorationContext<'_>) -> ChromeSpec {
        self.evaluate(ctx)
    }
}

fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

fn wildcard_match_ascii_icase(pattern: &str, text: &str) -> bool {
    let pat = pattern.as_bytes();
    let txt = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < txt.len() {
        if pi < pat.len() && pat[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if pi < pat.len() && pat[pi].eq_ignore_ascii_case(&txt[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    pat[pi..].iter().all(|&byte| byte == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_default_chrome_cascade_resolves_focus_and_urgent_states() {
        let set = CompiledChromeSet::builtin_default();

        let focused = WindowDecorationContext {
            window_id: WindowId(1),
            focused: true,
            ..WindowDecorationContext::default()
        };
        let f_spec = set.evaluate(&focused);
        assert_eq!(f_spec.titlebar.background, ChromeBackground::Bar);
        assert_eq!(f_spec.titlebar.divider, ChromeDivider::Subtle);
        assert_eq!(f_spec.titlebar.button_side, ButtonSide::Right);
        assert_eq!(
            f_spec.titlebar.buttons,
            vec![
                TitlebarButton::Pin,
                TitlebarButton::Minimize,
                TitlebarButton::Maximize,
                TitlebarButton::Close
            ]
        );

        let unfocused = WindowDecorationContext {
            focused: false,
            ..focused.clone()
        };
        assert_eq!(
            set.evaluate(&unfocused).titlebar.background,
            ChromeBackground::Raised
        );

        let urgent = WindowDecorationContext {
            urgent: true,
            ..focused
        };
        let u_spec = set.evaluate(&urgent);
        assert_eq!(u_spec.titlebar.divider, ChromeDivider::Accent);
        assert_eq!(u_spec.tab_strip.divider, ChromeDivider::Accent);
        assert_eq!(
            u_spec.tab_strip.urgent_indicator,
            Some(ColorRef::token("border.danger"))
        );
    }

    #[test]
    fn wildcard_matcher_handles_exact_prefix_suffix_and_contains() {
        for (pattern, candidate, expected) in [
            ("firefox", "Firefox", true),
            ("firefox", "firefox-beta", false),
            ("org.kde.*", "org.kde.dolphin", true),
            ("*ghostty*", "com.mitchellh.ghostty", true),
            ("*", "anything", true),
            ("alacritty*", "foot", false),
        ] {
            assert_eq!(
                StringMatcher::new(pattern).matches(candidate),
                expected,
                "{pattern} vs {candidate}"
            );
        }
    }

    #[test]
    fn sanitization_enforces_button_cap_and_clamps_non_finite_values() {
        let spec = ChromeSpec {
            titlebar: TitlebarRecipe {
                height: Some(f32::NAN),
                padding_x: Some(999.0),
                buttons: vec![TitlebarButton::Close; 12],
                button_size: Some(2.0),
                button_gap: Some(-4.0),
                ..TitlebarRecipe::default()
            },
            tab_strip: TabStripRecipe {
                height: Some(999.0),
                padding_y: Some(f32::INFINITY),
                indicator_height: 99.0,
                compact_indicator_thickness: 99,
                close_size: Some(f32::NEG_INFINITY),
                ..TabStripRecipe::default()
            },
        }
        .sanitized();

        assert_eq!(spec.titlebar.height, Some(41.0));
        assert_eq!(spec.titlebar.padding_x, Some(MAX_CHROME_PADDING_PX));
        assert_eq!(spec.titlebar.buttons.len(), MAX_TITLEBAR_BUTTONS);
        assert_eq!(spec.titlebar.button_size, Some(MIN_BUTTON_SIZE_PX));
        assert_eq!(spec.titlebar.button_gap, Some(0.0));
        assert_eq!(spec.tab_strip.height, Some(MAX_CHROME_HEIGHT_PX));
        assert_eq!(spec.tab_strip.padding_y, Some(2.0));
        assert_eq!(spec.tab_strip.indicator_height, MAX_TAB_INDICATOR_PX);
        assert_eq!(
            spec.tab_strip.compact_indicator_thickness,
            MAX_COMPACT_INDICATOR_PX
        );
        assert_eq!(spec.tab_strip.close_size, Some(32.0));
    }

    #[test]
    fn context_fingerprint_changes_on_state_mutations() {
        let base = WindowDecorationContext::default();
        let mut focused = base.clone();
        focused.focused = true;
        let mut chrome = base.clone();
        chrome.chrome_mode = ChromeMode::TabStrip;
        let mut titled = base.clone();
        titled.title = "Terminal";
        assert_ne!(base.state_fingerprint(), focused.state_fingerprint());
        assert_ne!(base.state_fingerprint(), chrome.state_fingerprint());
        assert_ne!(base.state_fingerprint(), titled.state_fingerprint());
    }
}
