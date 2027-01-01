// SPDX-License-Identifier: MIT

pub mod animator;
pub mod compiler;
pub mod hit_test;
pub mod label;
pub mod overview_card;
pub mod overview_filter;
pub mod overview_ghost;
pub mod overview_section;
pub mod overview_target;
pub mod policy;
pub mod preview;
pub mod renderer;
mod renderer_chrome;
pub mod resolve;
pub mod tab_strip;
mod window_style_bridge;

pub use hit_test::{
    ResizeEdge, SsdHitGeometry, SsdHitZone, TabSlotLayout, TabStripHitState, TitlebarButtonSlot,
    TitlebarLayout, compute_tab_strip_layout, compute_tab_strip_layout_for_state,
    compute_titlebar_layout, hit_test_window, hit_test_window_geometry_local,
    hit_test_window_local, inverse_transform_point, inverse_transform_point_with_y_offset,
    is_local_point_in_client_area,
};
pub use policy::{
    DEFAULT_CONTROL_ICON_PX, DEFAULT_CONTROL_TARGET_PX, DEFAULT_FOCUSED_BORDER_PX,
    DEFAULT_RESIZE_HANDLE_PX, DEFAULT_TAB_CLOSE_PAD_PX, DEFAULT_TAB_INDICATOR_PX,
    DEFAULT_UNFOCUSED_BORDER_PX, SsdInsets, SsdMetrics, SsdNegotiationMode, SsdNegotiationPolicy,
    SsdTabItem, SsdWindowSpec, SsdWindowState, compute_ssd_insets, negotiate_chrome_mode,
};
pub use preview::{build_ssd_preview_el, resolve_preview_decoration};
pub use renderer::{SsdFrameOutput, SsdSceneBuilder, SsdSyncOptions};

use std::collections::{HashMap, HashSet};

use kylver_core::{TabStripSpec, WindowDecorationContext, WindowId};
use kylver_kit::KylverLook;
use kylver_tokens::SemanticTokens;
use rune::text::Atlas;

pub use animator::DecorationAnimator;
pub use compiler::{
    BorderFxKind, CompiledPass, CompiledWindowDecoration, DecorationPass, GradientRingEffect,
    PlasmaBorderEffect, RenderMode, compile_window_decoration,
};
pub use label::{
    CompiledWindowLabel, DEFAULT_LABEL_HEIGHT, LABEL_WIDTH_BUCKET_PX, MAX_LABEL_HEIGHT,
    MAX_LABEL_WIDTH, MIN_LABEL_HEIGHT, MIN_LABEL_WIDTH, WindowLabelSpec, label_cache_key,
    normalize_label_height, quantize_label_width,
};
pub use overview_card::{
    CAPTION_AA_TARGET_CONTRAST, CAPTION_TITLE_TARGET_CONTRAST, CompiledOverviewCardFrame,
    DEFAULT_OVERVIEW_CARD_SIZE, FOCUSED_BADGE_LABEL, MAX_OVERVIEW_CARD_SIZE,
    MIN_CAPTION_NON_TEXT_CONTRAST, MIN_CAPTION_TEXT_CONTRAST, MIN_OVERVIEW_CARD_SIZE,
    OverviewCardFrameSpec, PROTECTED_PREVIEW_TITLE, blend_opaque, caption_surface_and_border,
    caption_text_colors, composite_over, contrast_ratio, normalize_card_frame_size, opaque_color,
    overview_card_frame_cache_key, protected_preview_surface_and_icon, readable_foreground,
};
pub use overview_filter::{
    CompiledOverviewHud, OVERVIEW_EMPTY_STATE_HEIGHT, OVERVIEW_EMPTY_STATE_MAX_WIDTH,
    OVERVIEW_EMPTY_STATE_MIN_WIDTH, OVERVIEW_FILTER_BAR_ACTION_HEIGHT, OVERVIEW_FILTER_BAR_HEIGHT,
    OVERVIEW_FILTER_BAR_MAX_WIDTH, OVERVIEW_FILTER_BAR_MIN_WIDTH, OVERVIEW_HUD_WIDTH_BUCKET_PX,
    OVERVIEW_STASH_FILTER_KEY, OverviewEmptyStateSpec, OverviewFilterBarSpec,
    OverviewSelectedAction, filter_bar_action_label, filter_bar_height,
    filter_bar_match_count_label, overview_empty_state_cache_key, overview_filter_bar_cache_key,
    quantize_empty_state_width, quantize_filter_bar_width,
};
pub use overview_ghost::{
    CompiledOverviewGhostCard, OVERVIEW_GHOST_ICON_SIZE, OverviewGhostCardSpec,
    overview_ghost_card_cache_key,
};
pub use overview_section::{
    CompiledOverviewSectionHeader, OVERVIEW_EMPTY_PREVIEW_HINT_TEXT,
    OVERVIEW_EMPTY_WORKSPACE_HINT_HEIGHT, OVERVIEW_EMPTY_WORKSPACE_HINT_TEXT,
    OVERVIEW_SECTION_HEADER_HEIGHT, OVERVIEW_SECTION_MAX_WIDTH, OVERVIEW_SECTION_MIN_WIDTH,
    OVERVIEW_SECTION_WIDTH_BUCKET_PX, OverviewEmptyHintKind, OverviewSectionHeaderSpec,
    format_section_badge_label, format_section_header_label, overview_empty_hint_cache_key,
    overview_empty_workspace_hint_cache_key, overview_section_header_cache_key,
    quantize_section_header_width,
};
pub use overview_target::{
    OVERVIEW_LAUNCH_EDIT_KEY, OVERVIEW_LAUNCH_RETRY_KEY, OVERVIEW_STASH_TARGET_STRIP_HEIGHT,
    OVERVIEW_STASH_TARGET_STRIP_MAX_WIDTH, OVERVIEW_TARGET_STRIP_HEIGHT,
    OVERVIEW_TARGET_STRIP_MAX_WIDTH, OVERVIEW_TARGET_STRIP_MIN_WIDTH, OverviewLaunchFailureAction,
    OverviewLaunchFailureInfo, OverviewStashRestoreInfo, OverviewTargetShortcuts,
    OverviewTargetStripSpec, overview_target_strip_cache_key, quantize_target_strip_width,
    target_strip_action_label, target_strip_display_title, target_strip_height, target_strip_width,
};
pub use resolve::{
    BleedInsets, BorderDashSpec, BorderPlacement, GlowPlacement, GlowPulseSpec, GradientKind,
    MAX_BLEED_PX, MAX_DECORATION_GRADIENT_STOPS, PLASMA_EFFECT_MARK_BASE, ResolvedBorderLayer,
    ResolvedBorderPaint, ResolvedDecoration, ResolvedGlowLayer, ResolvedGradientStop,
    ResolvedShadowLayer, resolve_color,
};
pub use tab_strip::{
    CompiledTabIndicator, TAB_BAR_THICKNESS_PX, TAB_EDGE_OFFSET_PX, TAB_SEGMENT_GAP_PX,
    TAB_TOTAL_PROPORTION, compile_tab_indicator, hit_test_tab_segment,
};

#[derive(Clone, Copy)]
pub struct ThemeRef<'a> {
    pub tokens: &'a SemanticTokens,
    pub revision: u64,
}

impl<'a> ThemeRef<'a> {
    #[must_use]
    pub const fn new(tokens: &'a SemanticTokens, revision: u64) -> Self {
        Self { tokens, revision }
    }
}

pub enum OverviewHudSpec<'a> {
    FilterBar(&'a OverviewFilterBarSpec),
    EmptyState(&'a OverviewEmptyStateSpec),
    TargetStrip(&'a OverviewTargetStripSpec),
}

pub enum OverviewSectionSpec<'a> {
    Header(&'a OverviewSectionHeaderSpec),
    EmptyHint {
        width: u32,
        kind: OverviewEmptyHintKind,
    },
}

pub struct SsdEngine {
    look: KylverLook,
    look_theme_revision: u64,
    revision: u64,
    animator: DecorationAnimator,
    label_compiler: label::LabelCompiler,
    resolved_fingerprints: HashMap<WindowId, (u64, u64, bool)>,
}

impl Default for SsdEngine {
    fn default() -> Self {
        Self::new(&SemanticTokens::dark_default(), 0)
    }
}

impl SsdEngine {
    #[must_use]
    pub fn new(tokens: &SemanticTokens, theme_revision: u64) -> Self {
        let look = KylverLook::from_tokens(tokens);
        let label_compiler = label::LabelCompiler::new(&look, theme_revision);
        Self {
            look,
            look_theme_revision: theme_revision,
            revision: 0,
            animator: DecorationAnimator::new(),
            label_compiler,
            resolved_fingerprints: HashMap::new(),
        }
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub const fn theme_revision(&self) -> u64 {
        self.look_theme_revision
    }

    #[must_use]
    pub fn has_window(&self, window_id: WindowId) -> bool {
        self.animator.current(window_id).is_some()
    }

    pub fn sync_theme(&mut self, tokens: &SemanticTokens, theme_revision: u64) {
        if self.look_theme_revision != theme_revision {
            self.look = KylverLook::from_tokens(tokens);
            self.look_theme_revision = theme_revision;
            self.resolved_fingerprints.clear();
            self.bump_revision();
        }
    }

    pub fn prune_closed_with(&mut self, mut is_live: impl FnMut(WindowId) -> bool) {
        let anim_removed = self.animator.prune_closed_with(&mut is_live);
        let before_fp = self.resolved_fingerprints.len();
        self.resolved_fingerprints.retain(|&id, _| is_live(id));
        if anim_removed || self.resolved_fingerprints.len() != before_fp {
            self.bump_revision();
        }
    }

    pub fn prune_closed(&mut self, live: &HashSet<WindowId>) {
        self.prune_closed_with(|id| live.contains(&id));
    }

    pub fn set_visible_windows(&mut self, visible: &HashSet<WindowId>, animations_enabled: bool) {
        if self
            .animator
            .set_visible_windows(visible, animations_enabled)
        {
            self.bump_revision();
        }
    }

    pub fn update_window(
        &mut self,
        ctx: &WindowDecorationContext<'_>,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) {
        self.sync_theme(tokens, theme_revision);
        let animations_enabled = tokens.motion.animations_enabled;
        let fp = ctx.state_fingerprint();
        if self.resolved_fingerprints.get(&ctx.window_id)
            == Some(&(fp, theme_revision, animations_enabled))
            && self.animator.current(ctx.window_id).is_some()
        {
            return;
        }
        let resolved = window_style_bridge::resolve_window_decoration(
            ctx,
            ThemeRef::new(tokens, theme_revision),
            &self.look,
        );
        if self
            .animator
            .set_window_target(ctx, resolved, animations_enabled)
        {
            self.bump_revision();
        }
        self.resolved_fingerprints
            .insert(ctx.window_id, (fp, theme_revision, animations_enabled));
    }

    pub fn tick(&mut self, dt_secs: f32, animations_enabled: bool) -> bool {
        let outcome = self.animator.step_with_change(dt_secs, animations_enabled);
        if outcome.changed {
            self.bump_revision();
        }
        outcome.animating
    }

    #[must_use]
    pub fn is_window_transitioning(&self, window_id: WindowId, animations_enabled: bool) -> bool {
        self.animator
            .is_window_transitioning(window_id, animations_enabled)
    }

    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.animator.is_animating()
    }

    #[must_use]
    pub fn compile_window(
        &self,
        window_id: WindowId,
        window_w: u32,
        window_h: u32,
        animations_enabled: bool,
    ) -> CompiledWindowDecoration {
        let Some(resolved) = self.animator.current(window_id) else {
            return CompiledWindowDecoration::empty();
        };
        compile_window_decoration(
            resolved,
            window_w,
            window_h,
            self.animator.elapsed_secs(),
            animations_enabled,
        )
    }

    fn compile_themed<S, T>(
        &mut self,
        spec: S,
        theme: ThemeRef<'_>,
        compile: impl FnOnce(&mut label::LabelCompiler, S, &KylverLook, u64) -> T,
    ) -> T {
        self.sync_theme(theme.tokens, theme.revision);
        compile(&mut self.label_compiler, spec, &self.look, theme.revision)
    }

    #[must_use]
    pub fn compile_window_label(
        &mut self,
        spec: &WindowLabelSpec,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> CompiledWindowLabel {
        self.compile_themed(
            spec,
            ThemeRef::new(tokens, theme_revision),
            label::LabelCompiler::compile,
        )
    }

    #[must_use]
    pub fn compile_overview_hud(
        &mut self,
        spec: OverviewHudSpec<'_>,
        theme: ThemeRef<'_>,
    ) -> CompiledOverviewHud {
        self.compile_themed(spec, theme, |compiler, hud, look, rev| match hud {
            OverviewHudSpec::FilterBar(s) => compiler.compile_overview_filter_bar(s, look, rev),
            OverviewHudSpec::EmptyState(s) => compiler.compile_overview_empty_state(s, look, rev),
            OverviewHudSpec::TargetStrip(s) => compiler.compile_overview_target_strip(s, look, rev),
        })
    }

    #[must_use]
    pub fn compile_overview_section(
        &mut self,
        spec: OverviewSectionSpec<'_>,
        theme: ThemeRef<'_>,
    ) -> CompiledOverviewSectionHeader {
        self.compile_themed(spec, theme, |compiler, section, look, rev| match section {
            OverviewSectionSpec::Header(s) => {
                compiler.compile_overview_section_header(s, look, rev)
            }
            OverviewSectionSpec::EmptyHint { width, kind } => {
                compiler.compile_overview_empty_hint((width, kind), look, rev)
            }
        })
    }

    #[must_use]
    pub fn compile_overview_card_frame(
        &mut self,
        spec: &OverviewCardFrameSpec,
        theme: ThemeRef<'_>,
    ) -> CompiledOverviewCardFrame {
        self.compile_themed(
            spec,
            theme,
            label::LabelCompiler::compile_overview_card_frame,
        )
    }

    #[must_use]
    pub fn compile_overview_ghost_card(
        &mut self,
        spec: &OverviewGhostCardSpec,
        theme: ThemeRef<'_>,
    ) -> CompiledOverviewGhostCard {
        self.compile_themed(
            spec,
            theme,
            label::LabelCompiler::compile_overview_ghost_card,
        )
    }

    #[must_use]
    pub fn glyph_atlas(&self) -> &Atlas {
        self.label_compiler.glyph_atlas()
    }

    #[must_use]
    pub fn compile_tab_indicator(
        &self,
        spec: &TabStripSpec,
        window_w: u32,
        window_h: u32,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> Option<CompiledTabIndicator> {
        if self.look_theme_revision == theme_revision {
            compile_tab_indicator(spec, window_w, window_h, &self.look, theme_revision)
        } else {
            let fresh_look = KylverLook::from_tokens(tokens);
            compile_tab_indicator(spec, window_w, window_h, &fresh_look, theme_revision)
        }
    }
}

#[cfg(test)]
mod tests {
    use kylver_core::{WindowDecorationContext, WindowId};
    use rune::render::{
        KIND_DASHED, KIND_EFFECT, KIND_GRADIENT, KIND_INSET, KIND_RECT, KIND_SHADOW,
    };

    use super::*;

    mod animation;
    mod badges;
    mod cards;
    mod continuous;
    mod decoration;
    mod hud;
    mod labels;
    mod overview_distinguish;
    mod stash_hud;
    mod tabs;

    fn has_color(instances: &[rune::render::Instance], rgba: [f32; 4]) -> bool {
        instances.iter().any(|inst| {
            (inst.fill[0] - rgba[0]).abs() < 1e-3
                && (inst.fill[1] - rgba[1]).abs() < 1e-3
                && (inst.fill[2] - rgba[2]).abs() < 1e-3
                && (inst.fill[3] - rgba[3]).abs() < 1e-3
        })
    }

    fn assert_clipped(
        instances: &[rune::render::Instance],
        (width, height): (u32, u32),
        subject: &str,
    ) {
        let max_x = width as f32 + 1.0;
        let max_y = height as f32 + 1.0;
        for inst in instances {
            let eff_right = if inst.clip[2] < 1e8 {
                (inst.rect[0] + inst.rect[2]).min(inst.clip[2])
            } else {
                inst.rect[0] + inst.rect[2]
            };
            let eff_bottom = if inst.clip[3] < 1e8 {
                (inst.rect[1] + inst.rect[3]).min(inst.clip[3])
            } else {
                inst.rect[1] + inst.rect[3]
            };
            assert!(
                eff_right <= max_x && eff_bottom <= max_y,
                "{subject} escaped pill bounds ({}x{}): rect={:?} clip={:?}",
                width,
                height,
                inst.rect,
                inst.clip
            );
        }
    }
}
