// SPDX-License-Identifier: MIT

//! Layout-aware in-compositor Server-Side Decorations (SSD) compiled to CPU-only Rune GPU
//! primitives.
//!
//! `kylver-ssd` is 100% safe Rust (`unsafe_code = "deny"`) with zero Smithay, Vulkan, or `wgpu`
//! dependencies. It provides:
//!
//! - [`policy`]: CSD/SSD negotiation ([`SsdNegotiationMode`], [`SsdNegotiationPolicy`],
//!   [`negotiate_decoration_style`]), semantic chrome sizing ([`SsdMetrics`], [`SsdInsets`]), and
//!   per-window decoration descriptors ([`SsdWindowSpec`], [`SsdWindowState`], [`SsdTabItem`]).
//! - [`hit_test`]: Inverse-transformed [`kylver_core::WindowPose`] coordinate mapping
//!   ([`inverse_transform_point`]), shared titlebar/tab-strip local layout math, and pure
//!   hit-testing ([`hit_test_window`], [`SsdHitZone`], [`ResizeEdge`]).
//! - [`renderer`]: CPU-only Rune instance builder ([`SsdSceneBuilder`], [`SsdFrameOutput`]) using
//!   `rune::Runtime` with `FontSmoothing::Off`, `kylver_kit::KylverLook`, and Lucide `IconName`
//!   vectors, with per-window dirty-signature caching so idle windows incur zero Rune relayout.
//! - [`animator`], [`compiler`], [`label`], [`overview_filter`], [`resolve`], [`tab_strip`], and
//!   [`SsdEngine`]: Luau-driven borders (solid, per-side, vertical/angled/conic gradients, dashed),
//!   analytic Gaussian drop shadows with interior hole punch-out for translucent windows,
//!   outer/inner glow, spring transitions, 9-slice / full-frame render planning, overview window
//!   label pills, overview live-filter / empty-state HUDs, and Niri-style tab strip indicators.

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
pub mod renderer;
pub mod resolve;
pub mod tab_strip;

pub use hit_test::{
    ResizeEdge, SsdHitGeometry, SsdHitZone, TabSlotLayout, TitlebarLayout,
    compute_tab_strip_layout, compute_titlebar_layout, hit_test_window,
    hit_test_window_geometry_local, hit_test_window_local, inverse_transform_point,
    inverse_transform_point_with_y_offset, is_local_point_in_client_area,
};
pub use policy::{
    DEFAULT_FOCUSED_BORDER_PX, DEFAULT_RESIZE_HANDLE_PX, DEFAULT_UNFOCUSED_BORDER_PX, SsdInsets,
    SsdMetrics, SsdNegotiationMode, SsdNegotiationPolicy, SsdTabItem, SsdWindowSpec,
    SsdWindowState, compute_ssd_insets, negotiate_decoration_style,
};
pub use renderer::{SsdFrameOutput, SsdSceneBuilder};

use std::collections::{HashMap, HashSet};

use kylver_core::{DecorationProvider, TabStripSpec, WindowDecorationContext, WindowId};
use kylver_kit::KylverLook;
use kylver_tokens::SemanticTokens;
use rune::text::Atlas;

pub use animator::DecorationAnimator;
pub use compiler::{
    CompiledPass, CompiledWindowDecoration, DecorationPass, GradientRingEffect, RenderMode,
    compile_window_decoration,
};
pub use label::{
    CompiledWindowLabel, DEFAULT_LABEL_HEIGHT, LABEL_WIDTH_BUCKET_PX, MAX_LABEL_HEIGHT,
    MAX_LABEL_WIDTH, MIN_LABEL_HEIGHT, MIN_LABEL_WIDTH, WindowLabelSpec, label_cache_key,
    normalize_label_height, quantize_label_width,
};
pub use overview_card::{
    CompiledOverviewCardFrame, DEFAULT_OVERVIEW_CARD_SIZE, MAX_OVERVIEW_CARD_SIZE,
    MIN_OVERVIEW_CARD_SIZE, OverviewCardFrameSpec, normalize_card_frame_size,
    overview_card_frame_cache_key,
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
    overview_empty_hint_cache_key, overview_empty_workspace_hint_cache_key,
    overview_section_header_cache_key, quantize_section_header_width,
};
pub use overview_target::{
    OVERVIEW_STASH_TARGET_STRIP_HEIGHT, OVERVIEW_STASH_TARGET_STRIP_MAX_WIDTH,
    OVERVIEW_TARGET_STRIP_HEIGHT, OVERVIEW_TARGET_STRIP_MAX_WIDTH, OVERVIEW_TARGET_STRIP_MIN_WIDTH,
    OverviewStashRestoreInfo, OverviewTargetStripSpec, overview_target_strip_cache_key,
    quantize_target_strip_width, target_strip_action_label, target_strip_display_title,
    target_strip_height, target_strip_width,
};
pub use resolve::{
    BleedInsets, ResolvedBorderLayer, ResolvedBorderPaint, ResolvedDecoration, ResolvedGlowLayer,
    ResolvedGradientStop, ResolvedShadowLayer, resolve_color, resolve_spec,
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

/// Stateful compositor-side SSD engine coordinating token look caching, per-window decoration
/// interpolation, Rune decoration compilation, overview label pills, and Niri-style tab strip
/// indicators.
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
    /// Creates a new [`SsdEngine`] initialized with `tokens` at `theme_revision`.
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

    /// Returns a monotonic revision counter that advances whenever theme tokens, tracked window
    /// targets, pruned windows, or active decoration animations change (including the final
    /// settling frame of a transition).
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Synchronizes the cached [`KylverLook`] whenever `theme_revision` advances.
    pub fn sync_theme(&mut self, tokens: &SemanticTokens, theme_revision: u64) {
        if self.look_theme_revision != theme_revision {
            self.look = KylverLook::from_tokens(tokens);
            self.look_theme_revision = theme_revision;
            self.resolved_fingerprints.clear();
            self.bump_revision();
        }
    }

    /// Removes animation and fingerprint cache state for closed windows using a caller-supplied
    /// liveness predicate.
    pub fn prune_closed_with(&mut self, mut is_live: impl FnMut(WindowId) -> bool) {
        let anim_removed = self.animator.prune_closed_with(&mut is_live);
        let before_fp = self.resolved_fingerprints.len();
        self.resolved_fingerprints.retain(|&id, _| is_live(id));
        if anim_removed || self.resolved_fingerprints.len() != before_fp {
            self.bump_revision();
        }
    }

    /// Removes animation and fingerprint cache state for closed windows.
    pub fn prune_closed(&mut self, live: &HashSet<WindowId>) {
        self.prune_closed_with(|id| live.contains(&id));
    }

    /// Evaluates `provider` when the decoration context, theme or motion setting changes.
    /// Ordinary focus changes switch the border immediately and fade the glow over 90 ms.
    pub fn update_window(
        &mut self,
        provider: &mut impl DecorationProvider,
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
        let spec = provider.resolve(ctx, theme_revision);
        let resolved = resolve_spec(&spec, tokens, &self.look);
        if self
            .animator
            .set_window_target(ctx, resolved, animations_enabled)
        {
            self.bump_revision();
        }
        self.resolved_fingerprints
            .insert(ctx.window_id, (fp, theme_revision, animations_enabled));
    }

    /// Advances active window decoration transitions and continuous animation timers by `dt_secs`.
    /// Returns `true` if another animation frame is needed.
    pub fn tick(&mut self, dt_secs: f32, animations_enabled: bool) -> bool {
        let outcome = self.animator.step_with_change(dt_secs, animations_enabled);
        if outcome.changed {
            self.bump_revision();
        }
        outcome.animating
    }

    /// Returns `true` when `window_id` has an active transition or, when
    /// `animations_enabled` is `true`, a continuous decoration effect.
    #[must_use]
    pub fn is_window_transitioning(&self, window_id: WindowId, animations_enabled: bool) -> bool {
        self.animator
            .is_window_transitioning(window_id, animations_enabled)
    }

    /// Returns `true` while any window decoration is transitioning or running a continuous effect.
    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.animator.is_animating()
    }

    /// Compiles the current interpolated decoration for `window_id` at pixel dimensions
    /// `(window_w, window_h)`.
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

    /// Compiles an overview window label pill into Rune GPU instances backed by this engine's
    /// shared CPU-rasterized glyph [`Atlas`].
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

    /// Compiles an overview section divider header (`WORKSPACE 1`, `WORKSPACE 2 · DP-2`, `STASH`)
    /// into Rune GPU instances backed by this engine's shared CPU-rasterized glyph [`Atlas`].
    #[must_use]
    pub fn compile_overview_section_header(
        &mut self,
        spec: &OverviewSectionHeaderSpec,
        theme: ThemeRef<'_>,
    ) -> CompiledOverviewSectionHeader {
        self.compile_themed(
            spec,
            theme,
            label::LabelCompiler::compile_overview_section_header,
        )
    }

    /// Compiles the compact inline empty-workspace hint strip rendered beneath an empty active
    /// workspace section into Rune GPU instances backed by this engine's shared glyph [`Atlas`].
    #[must_use]
    pub fn compile_overview_empty_workspace_hint(
        &mut self,
        width: u32,
        theme: ThemeRef<'_>,
    ) -> CompiledOverviewSectionHeader {
        self.compile_overview_empty_hint(width, OverviewEmptyHintKind::Workspace, theme)
    }

    #[must_use]
    pub fn compile_overview_empty_hint(
        &mut self,
        width: u32,
        kind: OverviewEmptyHintKind,
        theme: ThemeRef<'_>,
    ) -> CompiledOverviewSectionHeader {
        self.compile_themed(
            (width, kind),
            theme,
            label::LabelCompiler::compile_overview_empty_hint,
        )
    }

    /// Compiles a uniform square overview card frame variant into Rune GPU instances backed by
    /// this engine's shared CPU-rasterized glyph [`Atlas`].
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

    /// Compiles a uniform square overview ghost launcher card into Rune GPU instances backed by
    /// this engine's shared CPU-rasterized glyph [`Atlas`].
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

    /// Returns a shared reference to the engine's CPU-rasterized Rune glyph and SVG icon [`Atlas`]
    /// for uploading into `kylver_gpu::DecorationRenderHost`.
    #[must_use]
    pub fn glyph_atlas(&self) -> &Atlas {
        self.label_compiler.glyph_atlas()
    }

    /// Compiles a Niri-style tabbed column indicator strip and its window-relative click hit-test
    /// segments for a window of pixel size `(window_w, window_h)`.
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
    use kylver_core::{
        BorderDashSpec, BorderGradientSpec, BorderLayerSpec, BorderPaint, BorderWidths, ColorRef,
        CompiledDecorationSet, DecorationSpec, GradientKind, GradientStopSpec,
        WindowDecorationContext, WindowId,
    };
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
