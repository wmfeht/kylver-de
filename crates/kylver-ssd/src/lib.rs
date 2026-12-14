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
    OVERVIEW_EMPTY_STATE_MIN_WIDTH, OVERVIEW_FILTER_BAR_HEIGHT, OVERVIEW_FILTER_BAR_MAX_WIDTH,
    OVERVIEW_FILTER_BAR_MIN_WIDTH, OVERVIEW_HUD_WIDTH_BUCKET_PX, OverviewEmptyStateSpec,
    OverviewFilterBarSpec, overview_empty_state_cache_key, overview_filter_bar_cache_key,
    quantize_empty_state_width, quantize_filter_bar_width,
};
pub use overview_ghost::{
    CompiledOverviewGhostCard, OVERVIEW_GHOST_ICON_SIZE, OverviewGhostCardSpec,
    overview_ghost_card_cache_key,
};
pub use overview_section::{
    CompiledOverviewSectionHeader, OVERVIEW_EMPTY_WORKSPACE_HINT_HEIGHT,
    OVERVIEW_EMPTY_WORKSPACE_HINT_TEXT, OVERVIEW_SECTION_HEADER_HEIGHT, OVERVIEW_SECTION_MAX_WIDTH,
    OVERVIEW_SECTION_MIN_WIDTH, OVERVIEW_SECTION_WIDTH_BUCKET_PX, OverviewSectionHeaderSpec,
    overview_empty_workspace_hint_cache_key, overview_section_header_cache_key,
    quantize_section_header_width,
};
pub use resolve::{
    BleedInsets, ResolvedBorderLayer, ResolvedBorderPaint, ResolvedDecoration, ResolvedGlowLayer,
    ResolvedGradientStop, ResolvedShadowLayer, resolve_color, resolve_spec,
};
pub use tab_strip::{
    CompiledTabIndicator, TAB_BAR_THICKNESS_PX, TAB_EDGE_OFFSET_PX, TAB_SEGMENT_GAP_PX,
    TAB_TOTAL_PROPORTION, compile_tab_indicator, hit_test_tab_segment,
};

/// Stateful compositor-side SSD engine coordinating token look caching, per-window spring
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
    /// settling frame of a spring transition).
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

    /// Evaluates `provider` for `ctx` and updates the window's spring target when either the
    /// window's decoration context fingerprint or `theme_revision` changed.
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
            .set_target(ctx.window_id, resolved, animations_enabled)
        {
            self.bump_revision();
        }
        self.resolved_fingerprints
            .insert(ctx.window_id, (fp, theme_revision, animations_enabled));
    }

    /// Advances all active window decoration springs and continuous animation timers by `dt_secs`.
    /// Returns `true` if another animation frame is needed.
    pub fn tick(&mut self, dt_secs: f32, animations_enabled: bool) -> bool {
        let outcome = self.animator.step_with_change(dt_secs, animations_enabled);
        if outcome.changed {
            self.bump_revision();
        }
        outcome.animating
    }

    /// Returns `true` when `window_id` has an active unsettled spring transition or, when
    /// `animations_enabled` is `true`, a continuous decoration effect.
    #[must_use]
    pub fn is_window_transitioning(&self, window_id: WindowId, animations_enabled: bool) -> bool {
        self.animator
            .is_window_transitioning(window_id, animations_enabled)
    }

    /// Returns `true` while any window decoration is mid-spring or running a continuous effect.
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

    /// Compiles an overview window label pill into Rune GPU instances backed by this engine's
    /// shared CPU-rasterized glyph [`Atlas`].
    #[must_use]
    pub fn compile_window_label(
        &mut self,
        spec: &WindowLabelSpec,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> CompiledWindowLabel {
        self.sync_theme(tokens, theme_revision);
        self.label_compiler
            .compile(spec, &self.look, theme_revision)
    }

    /// Compiles the in-compositor overview live-filter bar pill into Rune GPU instances backed by
    /// this engine's shared CPU-rasterized glyph [`Atlas`].
    #[must_use]
    pub fn compile_overview_filter_bar(
        &mut self,
        spec: &OverviewFilterBarSpec,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> CompiledOverviewHud {
        self.sync_theme(tokens, theme_revision);
        self.label_compiler
            .compile_overview_filter_bar(spec, &self.look, theme_revision)
    }

    /// Compiles the centered in-compositor overview empty-state pill into Rune GPU instances
    /// backed by this engine's shared CPU-rasterized glyph [`Atlas`].
    #[must_use]
    pub fn compile_overview_empty_state(
        &mut self,
        spec: &OverviewEmptyStateSpec,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> CompiledOverviewHud {
        self.sync_theme(tokens, theme_revision);
        self.label_compiler
            .compile_overview_empty_state(spec, &self.look, theme_revision)
    }

    /// Compiles an overview section divider header (`WORKSPACE 1`, `WORKSPACE 2 · DP-2`, `STASH`)
    /// into Rune GPU instances backed by this engine's shared CPU-rasterized glyph [`Atlas`].
    #[must_use]
    pub fn compile_overview_section_header(
        &mut self,
        spec: &OverviewSectionHeaderSpec,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> CompiledOverviewSectionHeader {
        self.sync_theme(tokens, theme_revision);
        self.label_compiler
            .compile_overview_section_header(spec, &self.look, theme_revision)
    }

    /// Compiles the compact inline empty-workspace hint strip rendered beneath an empty active
    /// workspace section into Rune GPU instances backed by this engine's shared glyph [`Atlas`].
    #[must_use]
    pub fn compile_overview_empty_workspace_hint(
        &mut self,
        width: u32,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> CompiledOverviewSectionHeader {
        self.sync_theme(tokens, theme_revision);
        self.label_compiler
            .compile_overview_empty_workspace_hint(width, &self.look, theme_revision)
    }

    /// Compiles a uniform square overview card frame variant into Rune GPU instances backed by
    /// this engine's shared CPU-rasterized glyph [`Atlas`].
    #[must_use]
    pub fn compile_overview_card_frame(
        &mut self,
        spec: &OverviewCardFrameSpec,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> CompiledOverviewCardFrame {
        self.sync_theme(tokens, theme_revision);
        self.label_compiler
            .compile_overview_card_frame(spec, &self.look, theme_revision)
    }

    /// Compiles a uniform square overview ghost launcher card into Rune GPU instances backed by
    /// this engine's shared CPU-rasterized glyph [`Atlas`].
    #[must_use]
    pub fn compile_overview_ghost_card(
        &mut self,
        spec: &OverviewGhostCardSpec,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> CompiledOverviewGhostCard {
        self.sync_theme(tokens, theme_revision);
        self.label_compiler
            .compile_overview_ghost_card(spec, &self.look, theme_revision)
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

    #[test]
    fn default_focused_window_compiles_nine_slice_underlay_and_overlay_with_punch_out() {
        let tokens = SemanticTokens::dark_default();
        let mut set = CompiledDecorationSet::builtin_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        let ctx = WindowDecorationContext {
            window_id: WindowId(1),
            focused: true,
            ..WindowDecorationContext::default()
        };
        engine.update_window(&mut set, &ctx, &tokens, 1);
        let compiled = engine.compile_window(WindowId(1), 800, 600, true);

        // Rounded corners derived from base_radius(4.0) * scale(2.0) * roundness(1.0) = 8.0
        assert_eq!(compiled.client_radii, [8.0; 4]);
        assert!(compiled.continuous_corners);

        // Underlay: 1 drop shadow + 1 outer glow -> both KIND_SHADOW with interior hole punch-out
        let underlay = compiled.underlay.expect("underlay present");
        assert!(matches!(underlay.mode, RenderMode::NineSlice { .. }));
        assert_eq!(underlay.instances.len(), 2);
        for inst in &underlay.instances {
            assert_eq!(inst.params[1], KIND_SHADOW);
            assert!(
                inst.uv[2] > 0.0 && inst.uv[3] > 0.0,
                "punch-out hole must be set"
            );
        }

        // Overlay: 1 inner glow (KIND_INSET) + 1 solid border (KIND_RECT), 9-slice eligible
        let overlay = compiled.overlay.expect("overlay present");
        assert!(matches!(overlay.mode, RenderMode::NineSlice { .. }));
        assert_eq!(overlay.instances.len(), 2);
        assert_eq!(overlay.instances[0].params[1], KIND_INSET);
        assert_eq!(overlay.instances[1].params[1], KIND_RECT);
        assert_eq!(overlay.instances[1].fill, [0.0; 4]);
    }

    #[test]
    fn nine_slice_cache_key_is_invariant_to_window_resize() {
        let tokens = SemanticTokens::dark_default();
        let mut set = CompiledDecorationSet::builtin_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        let ctx = WindowDecorationContext {
            window_id: WindowId(1),
            focused: false,
            ..WindowDecorationContext::default()
        };
        engine.update_window(&mut set, &ctx, &tokens, 1);

        let small = engine.compile_window(WindowId(1), 400, 300, true);
        let big = engine.compile_window(WindowId(1), 1920, 1080, true);

        assert_eq!(
            small.underlay.as_ref().expect("u").mode.cache_key(),
            big.underlay.as_ref().expect("u").mode.cache_key()
        );
        assert_eq!(
            small.overlay.as_ref().expect("o").mode.cache_key(),
            big.overlay.as_ref().expect("o").mode.cache_key()
        );
    }

    #[test]
    fn gradient_and_dashed_borders_emit_expected_rune_primitives() {
        let tokens = SemanticTokens::dark_default();
        let look = KylverLook::from_tokens(&tokens);

        // 1. Vertical 2-stop linear gradient -> native KIND_GRADIENT
        let vertical = DecorationSpec {
            borders: vec![BorderLayerSpec {
                widths: BorderWidths::Uniform(2.0),
                paint: BorderPaint::Gradient(BorderGradientSpec {
                    kind: GradientKind::Linear,
                    angle_deg: 90.0,
                    speed_deg_per_sec: 0.0,
                    stops: vec![
                        GradientStopSpec {
                            pos: 0.0,
                            color: ColorRef::token("border.accent"),
                        },
                        GradientStopSpec {
                            pos: 1.0,
                            color: ColorRef::token("text.success"),
                        },
                    ],
                }),
                ..BorderLayerSpec::default()
            }],
            shadows: Vec::new(),
            ..DecorationSpec::default()
        };
        let v_res = resolve_spec(&vertical, &tokens, &look);
        let v_comp = compile_window_decoration(&v_res, 640, 480, 0.0, true);
        let v_ov = v_comp.overlay.expect("vertical overlay");
        assert!(matches!(v_ov.mode, RenderMode::FullFrame { .. }));
        assert_eq!(v_ov.instances[0].params[1], KIND_GRADIENT);

        // 2. Conic 3-stop gradient -> KIND_EFFECT + GradientRingEffect payload
        let conic = DecorationSpec {
            borders: vec![BorderLayerSpec {
                widths: BorderWidths::Uniform(3.0),
                paint: BorderPaint::Gradient(BorderGradientSpec {
                    kind: GradientKind::Conic,
                    angle_deg: 45.0,
                    speed_deg_per_sec: 30.0,
                    stops: vec![
                        GradientStopSpec {
                            pos: 0.0,
                            color: ColorRef::token("border.accent"),
                        },
                        GradientStopSpec {
                            pos: 0.5,
                            color: ColorRef::token("border.danger"),
                        },
                        GradientStopSpec {
                            pos: 1.0,
                            color: ColorRef::token("border.accent"),
                        },
                    ],
                }),
                ..BorderLayerSpec::default()
            }],
            shadows: Vec::new(),
            ..DecorationSpec::default()
        };
        let c_res = resolve_spec(&conic, &tokens, &look);
        let c_comp = compile_window_decoration(&c_res, 640, 480, 1.0, true);
        let c_ov = c_comp.overlay.expect("conic overlay");
        assert_eq!(c_ov.instances[0].params[1], KIND_EFFECT);
        assert_eq!(c_ov.gradient_effects.len(), 1);
        assert_eq!(c_ov.gradient_effects[0].stop_count, 3);

        // 3. Dashed border -> native KIND_DASHED
        let dashed = DecorationSpec {
            borders: vec![BorderLayerSpec {
                dash: Some(BorderDashSpec {
                    dash: 10.0,
                    gap: 6.0,
                    phase: 0.0,
                    speed: 20.0,
                }),
                ..BorderLayerSpec::default()
            }],
            shadows: Vec::new(),
            ..DecorationSpec::default()
        };
        let d_res = resolve_spec(&dashed, &tokens, &look);
        let d_comp = compile_window_decoration(&d_res, 640, 480, 0.5, true);
        let d_ov = d_comp.overlay.expect("dashed overlay");
        assert_eq!(d_ov.instances[0].params[1], KIND_DASHED);
    }

    #[test]
    fn drop_target_decoration_uses_nine_slice_fast_path_across_themes_and_respects_reduced_motion()
    {
        let set = CompiledDecorationSet::builtin_default();
        let drop_ctx = WindowDecorationContext {
            window_id: WindowId(42),
            drop_target: true,
            ..WindowDecorationContext::default()
        };
        let default_drop_spec = set.evaluate(&drop_ctx);

        // Also validate neon-style dual-tone solid rings + pulsing outer/inner glow stays 9-slice.
        let neon_drop_spec = DecorationSpec {
            borders: vec![
                BorderLayerSpec {
                    widths: BorderWidths::Uniform(3.0),
                    placement: kylver_core::BorderPlacement::Outside,
                    paint: BorderPaint::Solid(ColorRef::token("text.success")),
                    dash: None,
                    ..BorderLayerSpec::default()
                },
                BorderLayerSpec {
                    widths: BorderWidths::Uniform(1.5),
                    placement: kylver_core::BorderPlacement::Inside,
                    paint: BorderPaint::Solid(ColorRef::token_alpha("border.accent", 0.85)),
                    dash: None,
                    ..BorderLayerSpec::default()
                },
            ],
            glows: default_drop_spec.glows.clone(),
            ..default_drop_spec.clone()
        };

        let mut light_tokens = SemanticTokens::dark_default();
        light_tokens.is_light = true;

        for (label, tokens) in [
            ("dark", SemanticTokens::dark_default()),
            ("light", light_tokens),
        ] {
            let look = KylverLook::from_tokens(&tokens);
            for (pack, spec) in [("default", &default_drop_spec), ("neon", &neon_drop_spec)] {
                let resolved = resolve_spec(spec, &tokens, &look);
                let comp_t0 = compile_window_decoration(&resolved, 800, 600, 0.0, true);
                let comp_t1 = compile_window_decoration(&resolved, 800, 600, 0.9, true);

                let ul0 = comp_t0.underlay.as_ref().expect("drop_target underlay");
                let ov0 = comp_t0.overlay.as_ref().expect("drop_target overlay");
                assert!(
                    matches!(ul0.mode, RenderMode::NineSlice { .. }),
                    "{label}/{pack}: drop_target underlay must use NineSlice fast path"
                );
                assert!(
                    matches!(ov0.mode, RenderMode::NineSlice { .. }),
                    "{label}/{pack}: drop_target overlay must use NineSlice fast path"
                );
                assert!(
                    ov0.instances
                        .iter()
                        .all(|inst| inst.params[1] != KIND_DASHED),
                    "{label}/{pack}: drop_target must not emit KIND_DASHED instances"
                );
                // With animations enabled, breathing outer glow changes opacity between t=0 and t=0.9.
                let ul1 = comp_t1.underlay.as_ref().expect("drop_target underlay t1");
                assert_ne!(
                    ul0.mode.cache_key(),
                    ul1.mode.cache_key(),
                    "{label}/{pack}: breathing drop_target glow must animate when animations_enabled"
                );

                // Reduced motion (`animations_enabled = false`) must freeze pulse statically.
                let rm_t0 = compile_window_decoration(&resolved, 800, 600, 0.0, false);
                let rm_t1 = compile_window_decoration(&resolved, 800, 600, 0.9, false);
                assert_eq!(
                    rm_t0.underlay.expect("rm ul0").mode.cache_key(),
                    rm_t1.underlay.expect("rm ul1").mode.cache_key(),
                    "{label}/{pack}: reduced motion must freeze drop_target glow statically"
                );
            }
        }
    }

    #[test]
    fn spring_transition_converges_and_settles_to_idle() {
        let tokens = SemanticTokens::dark_default();
        let mut set = CompiledDecorationSet::builtin_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        let mut ctx = WindowDecorationContext {
            window_id: WindowId(5),
            focused: false,
            ..WindowDecorationContext::default()
        };
        engine.update_window(&mut set, &ctx, &tokens, 1);
        assert!(!engine.is_animating(), "initial state starts settled");

        ctx.focused = true;
        engine.update_window(&mut set, &ctx, &tokens, 1);
        assert!(
            engine.is_animating(),
            "focus change starts spring transition"
        );

        for _ in 0..120 {
            engine.tick(1.0 / 60.0, true);
        }
        assert!(
            !engine.is_animating(),
            "spring transition must settle to idle"
        );
    }

    #[test]
    fn window_label_compiles_populates_atlas_buckets_width_and_invalidates_cache_key() {
        let tokens = SemanticTokens::dark_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        let base_spec = WindowLabelSpec {
            window_id: WindowId(11),
            title: "kylver-de — crates/kylver-ssd/src/label.rs".to_owned(),
            app_id: "com.mitchellh.ghostty".to_owned(),
            badge: Some("Tab 2/3".to_owned()),
            origin_badge: None,
            stash_status: None,
            max_width: 263,
            height: DEFAULT_LABEL_HEIGHT,
            selected: false,
            hovered: false,
        };

        let first = engine.compile_window_label(&base_spec, &tokens, 1);
        assert!(
            !first.instances.is_empty(),
            "compiled label must emit Rune instances"
        );
        assert_eq!(first.width, quantize_label_width(263));
        assert_eq!(first.width, 248);
        assert_eq!(first.height, DEFAULT_LABEL_HEIGHT);
        assert!(
            engine.glyph_atlas().rasterized() > 0 && !engine.glyph_atlas().data.is_empty(),
            "compiling a label must rasterize glyphs/icons into the CPU glyph atlas"
        );

        // Identical inputs and minor width jitter within the same 16px bucket stay cache-stable.
        let mut jittered = base_spec.clone();
        jittered.max_width = 259; // still quantizes to 248
        let second = engine.compile_window_label(&jittered, &tokens, 1);
        assert_eq!(second.width, first.width);
        assert_eq!(second.cache_key, first.cache_key);
        assert_eq!(second.instances.len(), first.instances.len());

        // Selection change invalidates cache_key.
        let mut selected = base_spec.clone();
        selected.selected = true;
        let sel_compiled = engine.compile_window_label(&selected, &tokens, 1);
        assert_ne!(sel_compiled.cache_key, first.cache_key);

        // Hover change invalidates cache_key.
        let mut hovered = base_spec.clone();
        hovered.hovered = true;
        let hov_compiled = engine.compile_window_label(&hovered, &tokens, 1);
        assert_ne!(hov_compiled.cache_key, first.cache_key);
        assert_ne!(hov_compiled.cache_key, sel_compiled.cache_key);

        // Title change invalidates cache_key.
        let mut renamed = base_spec.clone();
        renamed.title = "Firefox — Documentation".to_owned();
        let renamed_compiled = engine.compile_window_label(&renamed, &tokens, 1);
        assert_ne!(renamed_compiled.cache_key, first.cache_key);

        // Theme revision bump invalidates cache_key.
        let rev2 = engine.compile_window_label(&base_spec, &tokens, 2);
        assert_ne!(rev2.cache_key, first.cache_key);

        // Width clamp bounds.
        assert_eq!(quantize_label_width(40), MIN_LABEL_WIDTH);
        assert!(quantize_label_width(999) <= MAX_LABEL_WIDTH);
        assert_eq!(normalize_label_height(0), DEFAULT_LABEL_HEIGHT);
    }

    #[test]
    fn tab_indicator_compiles_all_positions_and_hit_tests_segments_accurately() {
        use kylver_core::{TabEntrySpec, TabPosition, TabStripSpec};

        let tokens = SemanticTokens::dark_default();
        let engine = SsdEngine::new(&tokens, 1);

        let tabs = vec![
            TabEntrySpec {
                id: WindowId(101),
                active: true,
                urgent: false,
            },
            TabEntrySpec {
                id: WindowId(102),
                active: false,
                urgent: true,
            },
            TabEntrySpec {
                id: WindowId(103),
                active: false,
                urgent: false,
            },
        ];

        // Empty tab list or zero window dimensions return None.
        let empty_spec = TabStripSpec {
            position: TabPosition::Left,
            place_within_column: false,
            tabs: Vec::new(),
        };
        assert!(
            engine
                .compile_tab_indicator(&empty_spec, 800, 600, &tokens, 1)
                .is_none()
        );
        assert!(
            engine
                .compile_tab_indicator(
                    &TabStripSpec {
                        position: TabPosition::Left,
                        place_within_column: false,
                        tabs: tabs.clone(),
                    },
                    0,
                    600,
                    &tokens,
                    1,
                )
                .is_none()
        );

        let win_w = 800_u32;
        let win_h = 600_u32;

        for position in [
            TabPosition::Left,
            TabPosition::Right,
            TabPosition::Top,
            TabPosition::Bottom,
        ] {
            for place_within_column in [false, true] {
                let spec = TabStripSpec {
                    position,
                    place_within_column,
                    tabs: tabs.clone(),
                };
                let compiled = engine
                    .compile_tab_indicator(&spec, win_w, win_h, &tokens, 1)
                    .expect("non-empty tab strip must compile");

                assert_eq!(compiled.instances.len(), 3);
                assert_eq!(compiled.segments.len(), 3);
                for inst in &compiled.instances {
                    assert_eq!(inst.params[1], KIND_RECT);
                }

                // Active, urgent, and inactive segments must use distinct fill colors.
                assert_ne!(compiled.instances[0].fill, compiled.instances[1].fill);
                assert_ne!(compiled.instances[0].fill, compiled.instances[2].fill);
                assert_ne!(compiled.instances[1].fill, compiled.instances[2].fill);

                // Verify placement relative to window bounds.
                let first_rect = compiled.segments[0].1;
                match (position, place_within_column) {
                    (TabPosition::Left, false) => {
                        assert!(first_rect.x + first_rect.width <= 0.0);
                    }
                    (TabPosition::Left, true) => {
                        assert!(first_rect.x >= 0.0 && first_rect.x < 20.0);
                    }
                    (TabPosition::Right, false) => {
                        assert!(first_rect.x >= win_w as f32);
                    }
                    (TabPosition::Right, true) => {
                        assert!(first_rect.x + first_rect.width <= win_w as f32);
                        assert!(first_rect.x > (win_w - 20) as f32);
                    }
                    (TabPosition::Top, false) => {
                        assert!(first_rect.y + first_rect.height <= 0.0);
                    }
                    (TabPosition::Top, true) => {
                        assert!(first_rect.y >= 0.0 && first_rect.y < 20.0);
                    }
                    (TabPosition::Bottom, false) => {
                        assert!(first_rect.y >= win_h as f32);
                    }
                    (TabPosition::Bottom, true) => {
                        assert!(first_rect.y + first_rect.height <= win_h as f32);
                        assert!(first_rect.y > (win_h - 20) as f32);
                    }
                }

                // Hit-test every segment's center accurately.
                for &(expected_id, rect) in &compiled.segments {
                    let cx = rect.x + rect.width * 0.5;
                    let cy = rect.y + rect.height * 0.5;
                    assert_eq!(
                        hit_test_tab_segment(&compiled, cx, cy),
                        Some(expected_id),
                        "center hit-test failed for {position:?} inside={place_within_column}"
                    );
                }

                // Gap between segment 0 and segment 1 must miss.
                let r0 = compiled.segments[0].1;
                let r1 = compiled.segments[1].1;
                let (gx, gy) = if matches!(position, TabPosition::Left | TabPosition::Right) {
                    (r0.x + r0.width * 0.5, (r0.y + r0.height + r1.y) * 0.5)
                } else {
                    ((r0.x + r0.width + r1.x) * 0.5, r0.y + r0.height * 0.5)
                };
                assert_eq!(
                    hit_test_tab_segment(&compiled, gx, gy),
                    None,
                    "inter-segment gap must not hit any tab"
                );
                assert_eq!(hit_test_tab_segment(&compiled, -9999.0, -9999.0), None);
            }
        }
    }

    #[test]
    fn window_label_handles_empty_fallbacks_long_title_truncation_and_cache_eviction() {
        let tokens = SemanticTokens::dark_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        // 1. Both title and app_id empty -> falls back cleanly to "Window" + AppWindow icon.
        let both_empty = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(1),
                title: String::new(),
                app_id: String::new(),
                badge: None,
                origin_badge: None,
                stash_status: None,
                max_width: 240,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            },
            &tokens,
            1,
        );
        assert!(
            !both_empty.instances.is_empty(),
            "empty title+app_id must still render fallback Window label"
        );

        // 2. Empty title with non-empty app_id must NOT render app_id twice.
        let empty_title_app = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(2),
                title: String::new(),
                app_id: "foot".to_owned(),
                badge: None,
                origin_badge: None,
                stash_status: None,
                max_width: 240,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            },
            &tokens,
            1,
        );
        let distinct_two_line = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(3),
                title: "bash — ~/projects/kylver".to_owned(),
                app_id: "foot".to_owned(),
                badge: None,
                origin_badge: None,
                stash_status: None,
                max_width: 240,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            },
            &tokens,
            1,
        );
        let matching_case_app = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(4),
                title: "Foot".to_owned(),
                app_id: "foot".to_owned(),
                badge: None,
                origin_badge: None,
                stash_status: None,
                max_width: 240,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            },
            &tokens,
            1,
        );
        assert!(
            empty_title_app.instances.len() < distinct_two_line.instances.len(),
            "empty title + app_id ({}) should emit fewer instances than 2-line title+app_id ({})",
            empty_title_app.instances.len(),
            distinct_two_line.instances.len()
        );
        assert_eq!(
            empty_title_app.instances.len(),
            matching_case_app.instances.len(),
            "case-insensitive duplicate title/app_id must suppress redundant subtitle line"
        );

        // 3. Long title truncation stays strictly within the quantized pill width.
        let long_label = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(5),
                title: "Very Long Window Title That Should Ellipsize Cleanly Inside Compact Overview Pill Without Overflowing Right Edge".to_owned(),
                app_id: "org.mozilla.firefox.developer.edition.extra.long.identifier".to_owned(),
                badge: Some("Tab 3/5".to_owned()),
                origin_badge: None,
                stash_status: None,
                max_width: 168,
                height: DEFAULT_LABEL_HEIGHT,
                selected: true,
                hovered: false,
            },
            &tokens,
            1,
        );
        assert_eq!(long_label.width, quantize_label_width(168));
        let max_x = long_label.width as f32 + 1.0;
        let max_y = long_label.height as f32 + 1.0;
        for inst in &long_label.instances {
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
                "truncated label instance escaped pill bounds ({}x{}): rect={:?} clip={:?}",
                long_label.width,
                long_label.height,
                inst.rect,
                inst.clip
            );
        }

        // 4. Bounded CPU cache eviction (> 128 distinct labels).
        let mut first_key = 0_u64;
        for i in 0..145_u32 {
            let compiled = engine.compile_window_label(
                &WindowLabelSpec {
                    window_id: WindowId(u64::from(i) + 100),
                    title: format!("Window #{i}"),
                    app_id: "com.example.app".to_owned(),
                    badge: None,
                    origin_badge: None,
                    stash_status: None,
                    max_width: 240,
                    height: DEFAULT_LABEL_HEIGHT,
                    selected: false,
                    hovered: false,
                },
                &tokens,
                1,
            );
            if i == 0 {
                first_key = compiled.cache_key;
            }
            assert!(
                engine.label_compiler.cache_len() <= 128,
                "label cache must stay bounded at <= 128 entries, got {}",
                engine.label_compiler.cache_len()
            );
        }
        // Re-compiling an evicted entry still produces the exact same cache_key and non-empty instances.
        let recompiled = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(100),
                title: "Window #0".to_owned(),
                app_id: "com.example.app".to_owned(),
                badge: None,
                origin_badge: None,
                stash_status: None,
                max_width: 240,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            },
            &tokens,
            1,
        );
        assert_eq!(recompiled.cache_key, first_key);
        assert!(!recompiled.instances.is_empty());
    }

    #[test]
    fn tab_indicator_clamps_single_and_crowded_tiny_edges_and_invalidates_cache_key() {
        use kylver_core::{TabEntrySpec, TabPosition, TabStripSpec};

        let tokens = SemanticTokens::dark_default();
        let engine = SsdEngine::new(&tokens, 1);

        // 1. Single-tab column compiles cleanly and hit-tests its center.
        let single_spec = TabStripSpec {
            position: TabPosition::Left,
            place_within_column: true,
            tabs: vec![TabEntrySpec {
                id: WindowId(42),
                active: true,
                urgent: false,
            }],
        };
        let single = engine
            .compile_tab_indicator(&single_spec, 400, 300, &tokens, 1)
            .expect("single tab must compile");
        assert_eq!(single.instances.len(), 1);
        assert_eq!(single.segments.len(), 1);
        let r = single.segments[0].1;
        assert_eq!(
            hit_test_tab_segment(&single, r.x + r.width * 0.5, r.y + r.height * 0.5),
            Some(WindowId(42))
        );

        // 2. Crowded tiny edges must keep EVERY capsule strictly inside [1, surface_main - 1]
        //    with non-overlapping monotonic coordinates and zero surface overflow.
        for &(tab_count, win_w, win_h, position) in &[
            (10_usize, 120_u32, 24_u32, TabPosition::Left),
            (20_usize, 120_u32, 12_u32, TabPosition::Right),
            (12_usize, 20_u32, 100_u32, TabPosition::Top),
            (16_usize, 10_u32, 100_u32, TabPosition::Bottom),
        ] {
            let tabs = (0..tab_count)
                .map(|i| TabEntrySpec {
                    id: WindowId(i as u64 + 1),
                    active: i == 0,
                    urgent: i == 1,
                })
                .collect();
            let spec = TabStripSpec {
                position,
                place_within_column: false,
                tabs,
            };
            let compiled = engine
                .compile_tab_indicator(&spec, win_w, win_h, &tokens, 1)
                .expect("crowded tiny edge must compile");
            assert_eq!(compiled.instances.len(), tab_count);
            assert_eq!(compiled.segments.len(), tab_count);

            let is_vert = matches!(position, TabPosition::Left | TabPosition::Right);
            let main_limit = if is_vert {
                compiled.height as f32 - 1.0
            } else {
                compiled.width as f32 - 1.0
            };
            let cross_limit = if is_vert {
                compiled.width as f32 - 1.0
            } else {
                compiled.height as f32 - 1.0
            };
            let mut prev_end = 1.0_f32;
            for inst in &compiled.instances {
                let (m_start, m_len, c_start, c_len) = if is_vert {
                    (inst.rect[1], inst.rect[3], inst.rect[0], inst.rect[2])
                } else {
                    (inst.rect[0], inst.rect[2], inst.rect[1], inst.rect[3])
                };
                assert!(
                    m_start >= prev_end - 1e-4,
                    "segments must not overlap: m_start={m_start} prev_end={prev_end}"
                );
                assert!(m_len > 0.0, "segment main length must be positive");
                assert!(
                    m_start + m_len <= main_limit + 1e-4,
                    "segment overflowed main surface interior: {} > {}",
                    m_start + m_len,
                    main_limit
                );
                assert!(c_start >= 1.0 - 1e-4 && c_start + c_len <= cross_limit + 1e-4);
                prev_end = m_start + m_len;
            }
        }

        // 3. Cache key determinism and invalidation across every visual dimension.
        let base_tabs = vec![
            TabEntrySpec {
                id: WindowId(1),
                active: true,
                urgent: false,
            },
            TabEntrySpec {
                id: WindowId(2),
                active: false,
                urgent: false,
            },
        ];
        let base_spec = TabStripSpec {
            position: TabPosition::Left,
            place_within_column: false,
            tabs: base_tabs,
        };
        let k_base = engine
            .compile_tab_indicator(&base_spec, 800, 600, &tokens, 1)
            .expect("base")
            .cache_key;
        let k_same = engine
            .compile_tab_indicator(&base_spec, 800, 600, &tokens, 1)
            .expect("same")
            .cache_key;
        assert_eq!(k_base, k_same);

        let mut switched_active = base_spec.clone();
        switched_active.tabs[0].active = false;
        switched_active.tabs[1].active = true;
        assert_ne!(
            k_base,
            engine
                .compile_tab_indicator(&switched_active, 800, 600, &tokens, 1)
                .expect("active")
                .cache_key
        );

        let mut urgent_tab = base_spec.clone();
        urgent_tab.tabs[1].urgent = true;
        assert_ne!(
            k_base,
            engine
                .compile_tab_indicator(&urgent_tab, 800, 600, &tokens, 1)
                .expect("urgent")
                .cache_key
        );

        let mut pos_right = base_spec.clone();
        pos_right.position = TabPosition::Right;
        assert_ne!(
            k_base,
            engine
                .compile_tab_indicator(&pos_right, 800, 600, &tokens, 1)
                .expect("pos")
                .cache_key
        );

        let mut inside = base_spec.clone();
        inside.place_within_column = true;
        assert_ne!(
            k_base,
            engine
                .compile_tab_indicator(&inside, 800, 600, &tokens, 1)
                .expect("inside")
                .cache_key
        );

        assert_ne!(
            k_base,
            engine
                .compile_tab_indicator(&base_spec, 800, 900, &tokens, 1)
                .expect("resized")
                .cache_key
        );
        assert_ne!(
            k_base,
            engine
                .compile_tab_indicator(&base_spec, 800, 600, &tokens, 2)
                .expect("rev2")
                .cache_key
        );
    }

    #[test]
    fn overview_filter_bar_compiles_buckets_width_tints_zero_matches_and_shares_atlas() {
        let tokens = SemanticTokens::dark_default();
        let look = KylverLook::from_tokens(&tokens);
        let mut engine = SsdEngine::new(&tokens, 1);

        let atlas_ptr_before = std::ptr::from_ref(engine.glyph_atlas());
        assert_eq!(engine.glyph_atlas().rasterized(), 0);

        let base_spec = OverviewFilterBarSpec {
            query: "fire".to_owned(),
            matched_count: 2,
            total_count: 7,
            ghost_count: 0,
            workspace: 1,
            max_width: 405, // quantizes to 400
        };

        let first = engine.compile_overview_filter_bar(&base_spec, &tokens, 1);
        assert!(
            !first.instances.is_empty(),
            "filter bar must emit Rune instances"
        );
        assert_eq!(first.width, 400);
        assert_eq!(first.width, quantize_filter_bar_width(405));
        assert_eq!(first.height, OVERVIEW_FILTER_BAR_HEIGHT);
        assert_eq!(
            first.cache_key,
            overview_filter_bar_cache_key(&base_spec, 1)
        );
        assert_eq!(
            std::ptr::from_ref(engine.glyph_atlas()),
            atlas_ptr_before,
            "filter bar must share the single SsdEngine glyph atlas"
        );
        let rasterized_after_filter = engine.glyph_atlas().rasterized();
        assert!(
            rasterized_after_filter > 0 && !engine.glyph_atlas().data.is_empty(),
            "filter bar compilation must rasterize icon and text glyphs into the shared atlas"
        );

        // Minor width jitter inside the same 16px bucket hits cache cleanly.
        let mut jittered = base_spec.clone();
        jittered.max_width = 415; // still quantizes to 400
        let second = engine.compile_overview_filter_bar(&jittered, &tokens, 1);
        assert_eq!(second.width, first.width);
        assert_eq!(second.cache_key, first.cache_key);
        assert_eq!(second.instances.len(), first.instances.len());
        assert_eq!(engine.label_compiler.hud_cache_len(), 1);

        // Zero matches tints the counter badge with `look.text_danger`.
        let mut zero_match = base_spec.clone();
        zero_match.matched_count = 0;
        let zero_compiled = engine.compile_overview_filter_bar(&zero_match, &tokens, 1);
        assert_ne!(zero_compiled.cache_key, first.cache_key);
        let danger_rgba = look.text_danger.premul_srgb(1.0);
        let has_danger_tint = |instances: &[rune::render::Instance]| {
            instances.iter().any(|inst| {
                (inst.fill[0] - danger_rgba[0]).abs() < 1e-3
                    && (inst.fill[1] - danger_rgba[1]).abs() < 1e-3
                    && (inst.fill[2] - danger_rgba[2]).abs() < 1e-3
                    && (inst.fill[3] - danger_rgba[3]).abs() < 1e-3
            })
        };
        assert!(
            has_danger_tint(&zero_compiled.instances),
            "0-match filter bar must tint match badge with text_danger"
        );
        assert!(
            !has_danger_tint(&first.instances),
            "non-zero match filter bar must not use danger tint"
        );

        // Query change, total_count change, workspace change, and theme revision bump all
        // invalidate cache_key.
        let mut other_query = base_spec.clone();
        other_query.query = "firefox".to_owned();
        assert_ne!(
            engine
                .compile_overview_filter_bar(&other_query, &tokens, 1)
                .cache_key,
            first.cache_key
        );

        let mut other_total = base_spec.clone();
        other_total.total_count = 9;
        assert_ne!(
            engine
                .compile_overview_filter_bar(&other_total, &tokens, 1)
                .cache_key,
            first.cache_key
        );

        let mut other_ws = base_spec.clone();
        other_ws.workspace = 3;
        assert_ne!(
            engine
                .compile_overview_filter_bar(&other_ws, &tokens, 1)
                .cache_key,
            first.cache_key
        );

        let rev2 = engine.compile_overview_filter_bar(&base_spec, &tokens, 2);
        assert_ne!(rev2.cache_key, first.cache_key);

        // Very long query truncates strictly inside the quantized pill bounds without overflowing
        // the caret or counter badge.
        let long_spec = OverviewFilterBarSpec {
            query: "super-long-filter-query-that-must-truncate-cleanly-without-pushing-out-the-badge-0123456789"
                .to_owned(),
            matched_count: 1,
            total_count: 42,
            ghost_count: 0,
            workspace: 1,
            max_width: OVERVIEW_FILTER_BAR_MIN_WIDTH,
        };
        let long_compiled = engine.compile_overview_filter_bar(&long_spec, &tokens, 2);
        assert_eq!(long_compiled.width, OVERVIEW_FILTER_BAR_MIN_WIDTH);
        let max_x = long_compiled.width as f32 + 1.0;
        let max_y = long_compiled.height as f32 + 1.0;
        for inst in &long_compiled.instances {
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
                "filter bar instance escaped pill bounds ({}x{}): rect={:?} clip={:?}",
                long_compiled.width,
                long_compiled.height,
                inst.rect,
                inst.clip
            );
        }

        // Verify the 2px x 16px accent caret rect is emitted inside the filter bar.
        let accent_rgba = look.text_accent.premul_srgb(1.0);
        assert!(
            first.instances.iter().any(|inst| {
                inst.params[1] == KIND_RECT
                    && (inst.rect[2] - 2.0).abs() < 0.25
                    && (inst.rect[3] - 16.0).abs() < 0.25
                    && (inst.fill[0] - accent_rgba[0]).abs() < 1e-3
                    && (inst.fill[1] - accent_rgba[1]).abs() < 1e-3
                    && (inst.fill[2] - accent_rgba[2]).abs() < 1e-3
            }),
            "filter bar must emit the 2px x 16px accent caret rect"
        );

        // Width clamp bounds.
        assert_eq!(
            quantize_filter_bar_width(100),
            OVERVIEW_FILTER_BAR_MIN_WIDTH
        );
        assert_eq!(
            quantize_filter_bar_width(999),
            OVERVIEW_FILTER_BAR_MAX_WIDTH
        );

        // Bounded HUD cache eviction (> 32 distinct HUD entries).
        for i in 0..40_u32 {
            let _ = engine.compile_overview_filter_bar(
                &OverviewFilterBarSpec {
                    query: format!("q{i}"),
                    matched_count: 1,
                    total_count: 5,
                    ghost_count: 0,
                    workspace: 1,
                    max_width: 400,
                },
                &tokens,
                2,
            );
            assert!(
                engine.label_compiler.hud_cache_len() <= 32,
                "HUD cache must stay bounded at <= 32 entries, got {}",
                engine.label_compiler.hud_cache_len()
            );
        }
    }

    #[test]
    fn overview_empty_state_handles_empty_workspace_vs_no_matches_bounds_and_shared_atlas() {
        let tokens = SemanticTokens::dark_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        // Compile a window label, a filter bar, and both empty-state modes on the same engine to
        // verify all three rasterize into the single shared atlas.
        let _label = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(1),
                title: "Terminal".to_owned(),
                app_id: "foot".to_owned(),
                ..WindowLabelSpec::default()
            },
            &tokens,
            1,
        );
        let atlas_after_label = engine.glyph_atlas().rasterized();
        assert!(atlas_after_label > 0);

        let empty_ws_spec = OverviewEmptyStateSpec {
            query: String::new(),
            workspace: 3,
            max_width: 350, // quantizes to 344 (280 + 4 * 16)
        };
        let empty_ws = engine.compile_overview_empty_state(&empty_ws_spec, &tokens, 1);
        assert!(!empty_ws.instances.is_empty());
        assert_eq!(empty_ws.width, 344);
        assert_eq!(empty_ws.width, quantize_empty_state_width(350));
        assert_eq!(empty_ws.height, OVERVIEW_EMPTY_STATE_HEIGHT);
        assert_eq!(
            empty_ws.cache_key,
            overview_empty_state_cache_key(&empty_ws_spec, 1)
        );
        assert!(
            engine.glyph_atlas().rasterized() >= atlas_after_label,
            "shared atlas rasterized count must advance monotonically"
        );

        // Non-empty query renders no-matches state with distinct cache key and geometry.
        let no_match_spec = OverviewEmptyStateSpec {
            query: "nonexistent-window-query-that-should-ellipsize-cleanly-inside-pill".to_owned(),
            workspace: 3,
            max_width: OVERVIEW_EMPTY_STATE_MIN_WIDTH,
        };
        let no_match = engine.compile_overview_empty_state(&no_match_spec, &tokens, 1);
        assert!(!no_match.instances.is_empty());
        assert_eq!(no_match.width, OVERVIEW_EMPTY_STATE_MIN_WIDTH);
        assert_ne!(no_match.cache_key, empty_ws.cache_key);

        let max_x = no_match.width as f32 + 1.0;
        let max_y = no_match.height as f32 + 1.0;
        for inst in &no_match.instances {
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
                "empty-state instance escaped pill bounds ({}x{}): rect={:?} clip={:?}",
                no_match.width,
                no_match.height,
                inst.rect,
                inst.clip
            );
        }

        // Cache hit on same bucket & invalidation on workspace / theme revision changes.
        let mut same_bucket = empty_ws_spec.clone();
        same_bucket.max_width = 359; // still quantizes to 344
        assert_eq!(
            engine
                .compile_overview_empty_state(&same_bucket, &tokens, 1)
                .cache_key,
            empty_ws.cache_key
        );

        let mut other_ws = empty_ws_spec.clone();
        other_ws.workspace = 4;
        assert_ne!(
            engine
                .compile_overview_empty_state(&other_ws, &tokens, 1)
                .cache_key,
            empty_ws.cache_key
        );

        assert_ne!(
            engine
                .compile_overview_empty_state(&empty_ws_spec, &tokens, 2)
                .cache_key,
            empty_ws.cache_key
        );

        // Domain separation: filter bar and empty state keys never collide.
        let filter_key = overview_filter_bar_cache_key(
            &OverviewFilterBarSpec {
                query: String::new(),
                matched_count: 0,
                total_count: 0,
                ghost_count: 0,
                workspace: 3,
                max_width: 350,
            },
            1,
        );
        assert_ne!(filter_key, empty_ws.cache_key);

        // Width clamp bounds.
        assert_eq!(
            quantize_empty_state_width(120),
            OVERVIEW_EMPTY_STATE_MIN_WIDTH
        );
        assert!(quantize_empty_state_width(999) <= OVERVIEW_EMPTY_STATE_MAX_WIDTH);
    }

    #[test]
    fn update_window_caches_by_fingerprint_and_re_resolves_on_changes_or_prune() {
        struct CountingProvider {
            inner: CompiledDecorationSet,
            calls: usize,
        }

        impl DecorationProvider for CountingProvider {
            fn resolve(
                &mut self,
                ctx: &WindowDecorationContext<'_>,
                theme_revision: u64,
            ) -> DecorationSpec {
                self.calls += 1;
                self.inner.resolve(ctx, theme_revision)
            }
        }

        let tokens = SemanticTokens::dark_default();
        let mut provider = CountingProvider {
            inner: CompiledDecorationSet::builtin_default(),
            calls: 0,
        };
        let mut engine = SsdEngine::new(&tokens, 1);

        let mut ctx = WindowDecorationContext {
            window_id: WindowId(7),
            focused: false,
            title: "Terminal",
            scale: 1.0,
            ..WindowDecorationContext::default()
        };

        // First call resolves; repeated identical calls hit the fingerprint cache.
        engine.update_window(&mut provider, &ctx, &tokens, 1);
        assert_eq!(provider.calls, 1);
        for _ in 0..10 {
            engine.update_window(&mut provider, &ctx, &tokens, 1);
        }
        assert_eq!(provider.calls, 1);

        // Focus change invalidates cache immediately.
        ctx.focused = true;
        engine.update_window(&mut provider, &ctx, &tokens, 1);
        assert_eq!(provider.calls, 2);
        engine.update_window(&mut provider, &ctx, &tokens, 1);
        assert_eq!(provider.calls, 2);

        // Scale change invalidates cache.
        ctx.scale = 0.65;
        engine.update_window(&mut provider, &ctx, &tokens, 1);
        assert_eq!(provider.calls, 3);

        // Title change invalidates cache.
        ctx.title = "Editor";
        engine.update_window(&mut provider, &ctx, &tokens, 1);
        assert_eq!(provider.calls, 4);

        // Theme revision bump invalidates cache.
        engine.update_window(&mut provider, &ctx, &tokens, 2);
        assert_eq!(provider.calls, 5);
        engine.update_window(&mut provider, &ctx, &tokens, 2);
        assert_eq!(provider.calls, 5);

        // Pruning closed window removes both animation state and fingerprint entry.
        engine.prune_closed_with(|id| id != WindowId(7));
        assert!(engine.animator.current(WindowId(7)).is_none());
        assert!(!engine.resolved_fingerprints.contains_key(&WindowId(7)));

        // Re-adding window resolves again.
        engine.update_window(&mut provider, &ctx, &tokens, 2);
        assert_eq!(provider.calls, 6);
    }

    #[test]
    fn animator_step_stays_settled_and_prunes_closed_windows_with_predicate() {
        let tokens = SemanticTokens::dark_default();
        let look = KylverLook::from_tokens(&tokens);
        let set = CompiledDecorationSet::builtin_default();

        let unfocused = resolve_spec(
            &set.evaluate(&WindowDecorationContext {
                window_id: WindowId(1),
                focused: false,
                ..WindowDecorationContext::default()
            }),
            &tokens,
            &look,
        );
        let focused = resolve_spec(
            &set.evaluate(&WindowDecorationContext {
                window_id: WindowId(1),
                focused: true,
                ..WindowDecorationContext::default()
            }),
            &tokens,
            &look,
        );

        let mut animator = DecorationAnimator::new();
        animator.set_target(WindowId(1), unfocused.clone(), true);
        animator.set_target(WindowId(2), unfocused, true);
        assert!(!animator.is_animating());
        assert!(!animator.step(1.0 / 60.0, true));

        // Transition WindowId(1) -> focused, then step to rest.
        animator.set_target(WindowId(1), focused.clone(), true);
        assert!(animator.is_animating());
        for _ in 0..180 {
            if !animator.step(1.0 / 60.0, true) {
                break;
            }
        }
        assert!(!animator.is_animating());
        assert_eq!(animator.current(WindowId(1)), Some(&focused));

        // Pointer identity of last_resolved's border buffer stays stable on subsequent idle steps
        // because settled windows must not re-clone `target` into `last_resolved`.
        let settled_ptr = animator.current(WindowId(1)).expect("w1").borders.as_ptr();
        for _ in 0..10 {
            assert!(!animator.step(1.0 / 60.0, true));
        }
        assert_eq!(
            animator.current(WindowId(1)).expect("w1").borders.as_ptr(),
            settled_ptr,
            "settled step must not re-clone target into last_resolved"
        );

        // prune_closed_with drops only non-live windows.
        assert!(animator.prune_closed_with(|id| id == WindowId(1)));
        assert!(!animator.prune_closed_with(|id| id == WindowId(1)));
        assert!(animator.current(WindowId(1)).is_some());
        assert!(animator.current(WindowId(2)).is_none());
    }

    #[test]
    fn ssd_revision_and_window_transitioning_track_spring_settle_continuous_and_prune() {
        use kylver_core::{GlowLayerSpec, GlowPlacement, GlowPulseSpec};

        struct StaticProvider(DecorationSpec);
        impl DecorationProvider for StaticProvider {
            fn resolve(
                &mut self,
                _ctx: &WindowDecorationContext<'_>,
                _theme_revision: u64,
            ) -> DecorationSpec {
                self.0.clone()
            }
        }

        let tokens = SemanticTokens::dark_default();
        let mut set = CompiledDecorationSet::builtin_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        let win_a = WindowId(10);
        let win_b = WindowId(20);
        assert_eq!(engine.revision(), 0);
        assert!(!engine.is_window_transitioning(win_a, true));

        // Same theme revision does not bump revision; new theme revision does.
        engine.sync_theme(&tokens, 1);
        assert_eq!(engine.revision(), 0);
        engine.sync_theme(&tokens, 2);
        assert_eq!(engine.revision(), 1);

        // Initial window registration bumps revision once and starts settled.
        let mut ctx_a = WindowDecorationContext {
            window_id: win_a,
            focused: false,
            title: "Alpha",
            ..WindowDecorationContext::default()
        };
        let ctx_b = WindowDecorationContext {
            window_id: win_b,
            focused: false,
            title: "Beta",
            ..WindowDecorationContext::default()
        };
        engine.update_window(&mut set, &ctx_a, &tokens, 2);
        assert_eq!(engine.revision(), 2);
        engine.update_window(&mut set, &ctx_b, &tokens, 2);
        assert_eq!(engine.revision(), 3);
        assert!(!engine.is_window_transitioning(win_a, true));
        assert!(!engine.is_window_transitioning(win_b, true));

        // Redundant updates and title-only changes with identical resolved decoration do not bump.
        engine.update_window(&mut set, &ctx_a, &tokens, 2);
        assert_eq!(engine.revision(), 3);
        ctx_a.title = "Alpha Renamed";
        engine.update_window(&mut set, &ctx_a, &tokens, 2);
        assert_eq!(engine.revision(), 3);

        // Idle ticks keep revision constant.
        for _ in 0..5 {
            assert!(!engine.tick(1.0 / 60.0, true));
            assert_eq!(engine.revision(), 3);
        }

        // Focus change starts a spring transition on win_a only and bumps revision.
        ctx_a.focused = true;
        engine.update_window(&mut set, &ctx_a, &tokens, 2);
        let after_focus_rev = engine.revision();
        assert_eq!(after_focus_rev, 4);
        assert!(engine.is_window_transitioning(win_a, true));
        assert!(!engine.is_window_transitioning(win_b, true));

        // Every mid-transition tick AND the final settling tick (when tick() returns false)
        // must bump revision so callers can switch back to steady-state 9-slice patches!
        let mut prev_rev = after_focus_rev;
        let mut mid_frames = 0_u32;
        let mut saw_settling_frame = false;
        for _ in 0..240 {
            let animating = engine.tick(1.0 / 60.0, true);
            let now_rev = engine.revision();
            assert!(
                now_rev > prev_rev,
                "revision must bump on every active AND final settling tick (animating={animating}, prev={prev_rev}, now={now_rev})"
            );
            prev_rev = now_rev;
            if animating {
                mid_frames += 1;
                assert!(engine.is_window_transitioning(win_a, true));
                assert!(!engine.is_window_transitioning(win_b, true));
            } else {
                saw_settling_frame = true;
                assert!(
                    !engine.is_window_transitioning(win_a, true),
                    "window must no longer report transitioning on settling frame"
                );
                break;
            }
        }
        assert!(mid_frames > 0, "expected multi-frame spring transition");
        assert!(saw_settling_frame, "spring must converge and settle");

        // Subsequent idle ticks keep revision strictly constant.
        let settled_rev = engine.revision();
        for _ in 0..10 {
            assert!(!engine.tick(1.0 / 60.0, true));
            assert_eq!(engine.revision(), settled_rev);
        }

        // Continuous animation (breathing glow) reports transitioning iff animations_enabled.
        let win_c = WindowId(30);
        let mut pulse_provider = StaticProvider(DecorationSpec {
            glows: vec![GlowLayerSpec {
                placement: GlowPlacement::Outer,
                blur: 14.0,
                spread: 2.0,
                color: ColorRef::token("border.accent"),
                opacity: 0.6,
                pulse: Some(GlowPulseSpec {
                    period_secs: 2.0,
                    min_opacity: 0.2,
                    max_opacity: 0.9,
                }),
                ..GlowLayerSpec::default()
            }],
            shadows: Vec::new(),
            ..DecorationSpec::default()
        });
        let ctx_c = WindowDecorationContext {
            window_id: win_c,
            ..WindowDecorationContext::default()
        };
        engine.update_window(&mut pulse_provider, &ctx_c, &tokens, 2);
        assert!(engine.is_window_transitioning(win_c, true));
        assert!(!engine.is_window_transitioning(win_c, false));

        let before_pulse_tick = engine.revision();
        assert!(engine.tick(1.0 / 60.0, true));
        assert!(engine.revision() > before_pulse_tick);

        // Disabling animations stops continuous ticks (one transition tick, then idle).
        assert!(!engine.tick(1.0 / 60.0, false));
        let disabled_rev = engine.revision();
        assert!(!engine.tick(1.0 / 60.0, false));
        assert_eq!(engine.revision(), disabled_rev);

        // Re-enable continuous ticks so `any_continuous` is active, then prune win_c while
        // static windows win_a/win_b remain live: is_animating() must drop to false immediately
        // and subsequent idle ticks must keep revision strictly constant.
        assert!(engine.tick(1.0 / 60.0, true));
        assert!(engine.is_animating());

        // Pruning live windows is a no-op (revision unchanged); pruning closed win_c bumps.
        let before_prune = engine.revision();
        engine.prune_closed_with(|_| true);
        assert_eq!(engine.revision(), before_prune);

        engine.prune_closed_with(|id| id != win_c);
        let after_prune_rev = engine.revision();
        assert_eq!(after_prune_rev, before_prune + 1);
        assert!(!engine.is_window_transitioning(win_c, true));
        assert!(
            !engine.is_animating(),
            "pruning the last continuous window must clear any_continuous immediately"
        );
        for _ in 0..5 {
            assert!(!engine.tick(1.0 / 60.0, true));
            assert_eq!(
                engine.revision(),
                after_prune_rev,
                "subsequent idle ticks after pruning continuous window must not bump revision"
            );
        }

        // Second prune with same predicate removes nothing -> revision stays unchanged.
        engine.prune_closed_with(|id| id != win_c);
        assert_eq!(engine.revision(), after_prune_rev);
    }

    #[test]
    fn update_window_snaps_in_flight_transition_when_animations_disabled_at_same_theme_revision() {
        let mut tokens = SemanticTokens::dark_default();
        tokens.motion.animations_enabled = true;
        let mut set = CompiledDecorationSet::builtin_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        let win = WindowId(42);
        let mut ctx = WindowDecorationContext {
            window_id: win,
            focused: false,
            ..WindowDecorationContext::default()
        };
        engine.update_window(&mut set, &ctx, &tokens, 1);
        assert!(!engine.is_window_transitioning(win, true));

        // Trigger a spring transition on focus change.
        ctx.focused = true;
        engine.update_window(&mut set, &ctx, &tokens, 1);
        assert!(engine.is_window_transitioning(win, true));
        assert!(engine.tick(1.0 / 60.0, true));
        assert!(engine.is_window_transitioning(win, true));

        // Flip animations_enabled from true -> false without changing ctx or theme_revision:
        // update_window must not short-circuit on the fingerprint cache, must snap the window
        // out of transitioning, and must bump revision().
        let rev_before_snap = engine.revision();
        tokens.motion.animations_enabled = false;
        engine.update_window(&mut set, &ctx, &tokens, 1);
        assert!(
            !engine.is_window_transitioning(win, false),
            "disabling animations mid-transition must snap window out of transitioning"
        );
        assert!(
            !engine.is_window_transitioning(win, true),
            "snapped window must be settled"
        );
        assert_eq!(
            engine.revision(),
            rev_before_snap + 1,
            "snapping mid-transition must bump revision"
        );

        // Repeated update_window with animations still disabled is a cache hit (no revision bump).
        let rev_after_snap = engine.revision();
        engine.update_window(&mut set, &ctx, &tokens, 1);
        assert_eq!(engine.revision(), rev_after_snap);
    }

    #[test]
    fn animator_set_target_reports_changes_and_snaps_when_animations_disabled() {
        let tokens = SemanticTokens::dark_default();
        let look = KylverLook::from_tokens(&tokens);
        let set = CompiledDecorationSet::builtin_default();

        let unfocused = resolve_spec(
            &set.evaluate(&WindowDecorationContext {
                window_id: WindowId(1),
                focused: false,
                ..WindowDecorationContext::default()
            }),
            &tokens,
            &look,
        );
        let focused = resolve_spec(
            &set.evaluate(&WindowDecorationContext {
                window_id: WindowId(1),
                focused: true,
                ..WindowDecorationContext::default()
            }),
            &tokens,
            &look,
        );

        let mut animator = DecorationAnimator::new();
        assert!(animator.set_target(WindowId(1), unfocused.clone(), true));
        assert!(!animator.set_target(WindowId(1), unfocused, true));

        // Start spring transition -> returns true and marks window transitioning.
        assert!(animator.set_target(WindowId(1), focused.clone(), true));
        assert!(animator.is_window_transitioning(WindowId(1), true));
        // Repeating the exact same target while still animating does not restart or claim change.
        assert!(!animator.set_target(WindowId(1), focused.clone(), true));

        // Turning animations off snaps the in-flight transition to target and returns true.
        assert!(animator.set_target(WindowId(1), focused.clone(), false));
        assert!(!animator.is_window_transitioning(WindowId(1), false));
        assert_eq!(animator.current(WindowId(1)), Some(&focused));
        // Now settled -> repeating returns false.
        assert!(!animator.set_target(WindowId(1), focused, false));
    }

    #[test]
    fn ssd_engine_is_animating_immediately_tracks_continuous_decorations_before_first_tick() {
        use kylver_core::{DecorationTransitionSpec, GlowLayerSpec, GlowPlacement, GlowPulseSpec};

        struct MapProvider(HashMap<WindowId, DecorationSpec>);
        impl DecorationProvider for MapProvider {
            fn resolve(
                &mut self,
                ctx: &WindowDecorationContext<'_>,
                _theme_revision: u64,
            ) -> DecorationSpec {
                self.0.get(&ctx.window_id).cloned().unwrap_or_default()
            }
        }

        let conic_spec = DecorationSpec {
            borders: vec![BorderLayerSpec {
                widths: BorderWidths::Uniform(3.0),
                paint: BorderPaint::Gradient(BorderGradientSpec {
                    kind: GradientKind::Conic,
                    angle_deg: 0.0,
                    speed_deg_per_sec: 40.0,
                    stops: vec![
                        GradientStopSpec {
                            pos: 0.0,
                            color: ColorRef::token("border.accent"),
                        },
                        GradientStopSpec {
                            pos: 1.0,
                            color: ColorRef::token("border.danger"),
                        },
                    ],
                }),
                ..BorderLayerSpec::default()
            }],
            shadows: Vec::new(),
            transition: DecorationTransitionSpec {
                enabled: false,
                ..DecorationTransitionSpec::default()
            },
            ..DecorationSpec::default()
        };

        let dashed_spec = DecorationSpec {
            borders: vec![BorderLayerSpec {
                dash: Some(BorderDashSpec {
                    dash: 10.0,
                    gap: 6.0,
                    phase: 0.0,
                    speed: 20.0,
                }),
                ..BorderLayerSpec::default()
            }],
            shadows: Vec::new(),
            transition: DecorationTransitionSpec {
                enabled: false,
                ..DecorationTransitionSpec::default()
            },
            ..DecorationSpec::default()
        };

        let pulse_spec = DecorationSpec {
            glows: vec![GlowLayerSpec {
                placement: GlowPlacement::Outer,
                blur: 14.0,
                spread: 2.0,
                color: ColorRef::token("border.accent"),
                opacity: 0.6,
                pulse: Some(GlowPulseSpec {
                    period_secs: 2.0,
                    min_opacity: 0.2,
                    max_opacity: 0.9,
                }),
                ..GlowLayerSpec::default()
            }],
            shadows: Vec::new(),
            transition: DecorationTransitionSpec {
                enabled: false,
                ..DecorationTransitionSpec::default()
            },
            ..DecorationSpec::default()
        };

        let static_spec = DecorationSpec {
            borders: vec![BorderLayerSpec::default()],
            shadows: Vec::new(),
            transition: DecorationTransitionSpec {
                enabled: false,
                ..DecorationTransitionSpec::default()
            },
            ..DecorationSpec::default()
        };

        // 1. Brand-new window given each continuous decoration immediately reports
        //    SsdEngine::is_animating() == true without needing a prior tick().
        for (name, spec) in [
            ("conic", conic_spec.clone()),
            ("dashed", dashed_spec.clone()),
            ("pulse_glow", pulse_spec.clone()),
        ] {
            let tokens = SemanticTokens::dark_default();
            let mut engine = SsdEngine::new(&tokens, 1);
            let win = WindowId(50);
            let mut provider = MapProvider(HashMap::from([(win, spec)]));
            let ctx = WindowDecorationContext {
                window_id: win,
                ..WindowDecorationContext::default()
            };

            engine.update_window(&mut provider, &ctx, &tokens, 1);
            assert!(
                engine.is_window_transitioning(win, true),
                "{name}: window must report transitioning immediately"
            );
            assert!(
                engine.is_animating(),
                "{name}: SsdEngine::is_animating() must be true immediately before tick()"
            );
        }

        // 2. Updating an existing settled window from static -> continuous -> static and toggling
        //    tokens.motion.animations_enabled keeps is_animating() and revision() consistent.
        let mut tokens = SemanticTokens::dark_default();
        let mut engine = SsdEngine::new(&tokens, 1);
        let win = WindowId(60);
        let mut provider = MapProvider(HashMap::from([(win, static_spec.clone())]));
        let mut ctx = WindowDecorationContext {
            window_id: win,
            focused: false,
            ..WindowDecorationContext::default()
        };

        engine.update_window(&mut provider, &ctx, &tokens, 1);
        assert!(!engine.is_animating());

        // Switch existing settled window to continuous (focused change invalidates fingerprint).
        provider.0.insert(win, conic_spec);
        ctx.focused = true;
        engine.update_window(&mut provider, &ctx, &tokens, 1);
        assert!(engine.is_animating());
        assert!(engine.is_window_transitioning(win, true));

        // Disabling animations at the same theme revision clears is_animating() and bumps revision.
        let rev_before_disable = engine.revision();
        tokens.motion.animations_enabled = false;
        engine.update_window(&mut provider, &ctx, &tokens, 1);
        assert!(!engine.is_animating());
        assert!(!engine.is_window_transitioning(win, false));
        assert!(engine.revision() > rev_before_disable);

        // Re-enabling animations restores is_animating() and bumps revision.
        let rev_before_enable = engine.revision();
        tokens.motion.animations_enabled = true;
        engine.update_window(&mut provider, &ctx, &tokens, 1);
        assert!(engine.is_animating());
        assert!(engine.revision() > rev_before_enable);

        // Switching the sole continuous window back to static immediately clears is_animating().
        provider.0.insert(win, static_spec);
        ctx.focused = false;
        engine.update_window(&mut provider, &ctx, &tokens, 1);
        assert!(!engine.is_animating());
        assert!(!engine.is_window_transitioning(win, true));

        // Pruning a newly added continuous window immediately clears is_animating().
        let win_dashed = WindowId(61);
        provider.0.insert(win_dashed, dashed_spec);
        let ctx_dashed = WindowDecorationContext {
            window_id: win_dashed,
            ..WindowDecorationContext::default()
        };
        engine.update_window(&mut provider, &ctx_dashed, &tokens, 1);
        assert!(engine.is_animating());
        let live: HashSet<WindowId> = [win].into_iter().collect();
        engine.prune_closed(&live);
        assert!(!engine.is_animating());
    }

    #[test]
    fn overview_section_header_and_empty_hint_compile_cache_quantize_and_invalidate() {
        let tokens = SemanticTokens::dark_default();
        let look = KylverLook::from_tokens(&tokens);
        let mut engine = SsdEngine::new(&tokens, 1);

        let atlas_ptr = std::ptr::from_ref(engine.glyph_atlas());
        let base_spec = OverviewSectionHeaderSpec {
            label: "WORKSPACE 1 · DP-1".to_owned(),
            badge: Some("ACTIVE".to_owned()),
            width: 811, // quantizes to 800
            accent: true,
            is_empty_placeholder: false,
        };

        let first = engine.compile_overview_section_header(&base_spec, &tokens, 1);
        assert!(!first.instances.is_empty());
        assert_eq!(first.width, 800);
        assert_eq!(first.width, quantize_section_header_width(811));
        assert_eq!(first.height, OVERVIEW_SECTION_HEADER_HEIGHT);
        assert_eq!(
            first.cache_key,
            overview_section_header_cache_key(&base_spec, 1)
        );
        assert_eq!(std::ptr::from_ref(engine.glyph_atlas()), atlas_ptr);
        assert!(engine.glyph_atlas().rasterized() > 0);

        // Must emit a 1px horizontal hairline rule stretching toward the right edge.
        assert!(
            first.instances.iter().any(|inst| {
                inst.params[1] == KIND_RECT
                    && (inst.rect[3] - 1.0).abs() < 0.25
                    && inst.rect[2] > 100.0
            }),
            "section header must emit a 1px trailing horizontal hairline rule"
        );

        // Width jitter within the same 16px bucket hits the compiled cache with 0 extra entries.
        let mut jittered = base_spec.clone();
        jittered.width = 815; // still quantizes to 800
        let second = engine.compile_overview_section_header(&jittered, &tokens, 1);
        assert_eq!(second.cache_key, first.cache_key);
        assert_eq!(second.width, first.width);
        assert_eq!(engine.label_compiler.section_cache_len(), 1);

        // Non-accent variant produces distinct key and omits accent label tint.
        let mut muted_spec = base_spec.clone();
        muted_spec.accent = false;
        muted_spec.badge = None;
        let muted = engine.compile_overview_section_header(&muted_spec, &tokens, 1);
        assert_ne!(muted.cache_key, first.cache_key);
        let accent_rgba = look.text_accent.premul_srgb(1.0);
        let has_accent = |instances: &[rune::render::Instance]| {
            instances.iter().any(|inst| {
                (inst.fill[0] - accent_rgba[0]).abs() < 1e-3
                    && (inst.fill[1] - accent_rgba[1]).abs() < 1e-3
                    && (inst.fill[2] - accent_rgba[2]).abs() < 1e-3
            })
        };
        assert!(has_accent(&first.instances));
        assert!(!has_accent(&muted.instances));

        // Theme revision bump invalidates cache key and clears stale cache entries.
        let rev2 = engine.compile_overview_section_header(&base_spec, &tokens, 2);
        assert_ne!(rev2.cache_key, first.cache_key);

        // Inline empty-workspace hint compiles cleanly on the shared atlas with distinct domain key.
        let hint = engine.compile_overview_empty_workspace_hint(811, &tokens, 2);
        assert!(!hint.instances.is_empty());
        assert_eq!(hint.width, 800);
        assert_eq!(hint.height, OVERVIEW_EMPTY_WORKSPACE_HINT_HEIGHT);
        assert_eq!(
            hint.cache_key,
            overview_empty_workspace_hint_cache_key(811, 2)
        );
        assert_ne!(hint.cache_key, rev2.cache_key);

        // Width clamp bounds.
        assert_eq!(
            quantize_section_header_width(40),
            OVERVIEW_SECTION_MIN_WIDTH
        );
        assert_eq!(
            quantize_section_header_width(4000),
            OVERVIEW_SECTION_MAX_WIDTH
        );
    }

    #[test]
    fn overview_card_frame_shares_cache_key_across_cards_and_renders_stash_badges() {
        use kylver_core::StashSuspendState;

        let tokens = SemanticTokens::dark_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        let normal = OverviewCardFrameSpec {
            cell_size: 260,
            selected: false,
            hovered: false,
            stashed: false,
            suspend_state: StashSuspendState::Active,
        };
        let c1 = engine.compile_overview_card_frame(&normal, &tokens, 1);
        assert_eq!(c1.width, 260);
        assert_eq!(c1.height, 260);
        assert!(!c1.instances.is_empty());
        assert_eq!(c1.cache_key, overview_card_frame_cache_key(&normal, 1));

        // Identical visual variant (even with a different suspend_state when `!stashed`) shares
        // ONE compiled surface and hits cache cleanly.
        let normal_dup = OverviewCardFrameSpec {
            suspend_state: StashSuspendState::ProcessFrozen,
            ..normal
        };
        let c1_dup = engine.compile_overview_card_frame(&normal_dup, &tokens, 1);
        assert_eq!(c1_dup.cache_key, c1.cache_key);
        assert_eq!(engine.label_compiler.card_frame_cache_len(), 1);

        // Selected and hovered variants produce distinct keys.
        let selected = OverviewCardFrameSpec {
            selected: true,
            ..normal
        };
        let hovered = OverviewCardFrameSpec {
            hovered: true,
            ..normal
        };
        let c_sel = engine.compile_overview_card_frame(&selected, &tokens, 1);
        let c_hov = engine.compile_overview_card_frame(&hovered, &tokens, 1);
        assert_ne!(c_sel.cache_key, c1.cache_key);
        assert_ne!(c_hov.cache_key, c1.cache_key);
        assert_ne!(c_sel.cache_key, c_hov.cache_key);

        // Stashed variants emit subtle bottom accent bars with distinct cache keys for Frozen vs
        // Suspended vs Active (while unoccluded text status badges render in the label pill).
        let frozen = OverviewCardFrameSpec {
            stashed: true,
            suspend_state: StashSuspendState::ProcessFrozen,
            ..normal
        };
        let suspended = OverviewCardFrameSpec {
            stashed: true,
            suspend_state: StashSuspendState::WaylandSuspended,
            ..normal
        };
        let exempt = OverviewCardFrameSpec {
            stashed: true,
            suspend_state: StashSuspendState::StashedExempt,
            ..normal
        };
        let c_frozen = engine.compile_overview_card_frame(&frozen, &tokens, 1);
        let c_suspended = engine.compile_overview_card_frame(&suspended, &tokens, 1);
        let c_exempt = engine.compile_overview_card_frame(&exempt, &tokens, 1);

        assert!(c_frozen.instances.len() > c1.instances.len());
        assert!(c_suspended.instances.len() > c1.instances.len());
        assert!(c_exempt.instances.len() > c1.instances.len());
        assert_ne!(c_frozen.cache_key, c_suspended.cache_key);
        assert_ne!(c_frozen.cache_key, c_exempt.cache_key);
        assert_ne!(c_suspended.cache_key, c_exempt.cache_key);

        // Theme revision invalidates cache key.
        let rev2 = engine.compile_overview_card_frame(&normal, &tokens, 2);
        assert_ne!(rev2.cache_key, c1.cache_key);

        // Size clamp bounds.
        assert_eq!(normalize_card_frame_size(0), DEFAULT_OVERVIEW_CARD_SIZE);
        assert_eq!(normalize_card_frame_size(50), MIN_OVERVIEW_CARD_SIZE);
        assert_eq!(normalize_card_frame_size(999), MAX_OVERVIEW_CARD_SIZE);
    }

    #[test]
    fn overview_ghost_card_compiles_caches_invalidates_and_toggles_external_icon() {
        let tokens = SemanticTokens::dark_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        let fallback_spec = OverviewGhostCardSpec {
            cell_size: 260,
            app_id: "org.mozilla.firefox".to_owned(),
            icon_name: "firefox".to_owned(),
            name: "Firefox".to_owned(),
            selected: false,
            hovered: false,
            has_external_icon_texture: false,
        };
        let c1 = engine.compile_overview_ghost_card(&fallback_spec, &tokens, 1);
        assert_eq!(c1.width, 260);
        assert_eq!(c1.height, 260);
        assert!(!c1.instances.is_empty());
        assert_eq!(
            c1.cache_key,
            overview_ghost_card_cache_key(&fallback_spec, 1)
        );
        assert!(
            engine.glyph_atlas().rasterized() > 0 && !engine.glyph_atlas().data.is_empty(),
            "ghost card must rasterize + Launch text and fallback icon into shared atlas"
        );
        assert_eq!(engine.label_compiler.ghost_card_cache_len(), 1);

        // Exact repeat hits CPU instance cache without growing cache size.
        let c1_hit = engine.compile_overview_ghost_card(&fallback_spec, &tokens, 1);
        assert_eq!(c1_hit.cache_key, c1.cache_key);
        assert_eq!(c1_hit.instances.len(), c1.instances.len());
        assert_eq!(engine.label_compiler.ghost_card_cache_len(), 1);

        // Selected and hovered produce distinct cache keys.
        let selected_spec = OverviewGhostCardSpec {
            selected: true,
            ..fallback_spec.clone()
        };
        let hovered_spec = OverviewGhostCardSpec {
            hovered: true,
            ..fallback_spec.clone()
        };
        let c_sel = engine.compile_overview_ghost_card(&selected_spec, &tokens, 1);
        let c_hov = engine.compile_overview_ghost_card(&hovered_spec, &tokens, 1);
        assert_ne!(c_sel.cache_key, c1.cache_key);
        assert_ne!(c_hov.cache_key, c1.cache_key);
        assert_ne!(c_sel.cache_key, c_hov.cache_key);

        // External PNG icon toggle omits the fallback icon tile -> distinct cache key & fewer instances.
        let external_spec = OverviewGhostCardSpec {
            has_external_icon_texture: true,
            ..fallback_spec.clone()
        };
        let c_ext = engine.compile_overview_ghost_card(&external_spec, &tokens, 1);
        assert_ne!(c_ext.cache_key, c1.cache_key);
        assert!(
            c_ext.instances.len() < c1.instances.len(),
            "has_external_icon_texture=true ({}) must omit fallback icon instances ({})",
            c_ext.instances.len(),
            c1.instances.len()
        );

        // Different apps with external PNG textures share a single ghost frame cache key!
        let other_external = OverviewGhostCardSpec {
            app_id: "org.gimp.GIMP".to_owned(),
            icon_name: "gimp".to_owned(),
            name: "GIMP".to_owned(),
            ..external_spec.clone()
        };
        let c_ext_other = engine.compile_overview_ghost_card(&other_external, &tokens, 1);
        assert_eq!(c_ext_other.cache_key, c_ext.cache_key);

        // Theme revision bump invalidates cache key and clears stale entries.
        let rev2 = engine.compile_overview_ghost_card(&fallback_spec, &tokens, 2);
        assert_ne!(rev2.cache_key, c1.cache_key);
        assert_eq!(engine.label_compiler.ghost_card_cache_len(), 1);
    }

    #[test]
    fn overview_filter_bar_ghost_launch_badge_and_label_origin_badge_compile_cleanly() {
        use kylver_core::StashSuspendState;

        let tokens = SemanticTokens::dark_default();
        let look = KylverLook::from_tokens(&tokens);
        let mut engine = SsdEngine::new(&tokens, 1);

        // Filter bar with > 0 ghost apps uses accent styling ("Launch · N") both when 0 windows
        // matched AND when weak window matches coexist (matched_count > 0 && ghost_count > 0).
        let ghost_only_bar = engine.compile_overview_filter_bar(
            &OverviewFilterBarSpec {
                query: "gimp".to_owned(),
                matched_count: 0,
                total_count: 5,
                ghost_count: 2,
                workspace: 1,
                max_width: 400,
            },
            &tokens,
            1,
        );
        let ghost_with_weak_matches_bar = engine.compile_overview_filter_bar(
            &OverviewFilterBarSpec {
                query: "gimp".to_owned(),
                matched_count: 2,
                total_count: 5,
                ghost_count: 2,
                workspace: 1,
                max_width: 400,
            },
            &tokens,
            1,
        );
        let normal_match_bar = engine.compile_overview_filter_bar(
            &OverviewFilterBarSpec {
                query: "gimp".to_owned(),
                matched_count: 2,
                total_count: 5,
                ghost_count: 0,
                workspace: 1,
                max_width: 400,
            },
            &tokens,
            1,
        );
        let zero_bar = engine.compile_overview_filter_bar(
            &OverviewFilterBarSpec {
                query: "gimp".to_owned(),
                matched_count: 0,
                total_count: 5,
                ghost_count: 0,
                workspace: 1,
                max_width: 400,
            },
            &tokens,
            1,
        );
        assert_ne!(ghost_only_bar.cache_key, zero_bar.cache_key);
        assert_ne!(
            ghost_with_weak_matches_bar.cache_key,
            normal_match_bar.cache_key
        );

        let danger_rgba = look.text_danger.premul_srgb(1.0);
        let accent_fill_rgba = look.kit.alpha(look.accent, 0.18).premul_srgb(1.0);
        let has_color = |instances: &[rune::render::Instance], rgba: [f32; 4]| {
            instances.iter().any(|inst| {
                (inst.fill[0] - rgba[0]).abs() < 1e-3
                    && (inst.fill[1] - rgba[1]).abs() < 1e-3
                    && (inst.fill[2] - rgba[2]).abs() < 1e-3
                    && (inst.fill[3] - rgba[3]).abs() < 1e-3
            })
        };
        assert!(has_color(&zero_bar.instances, danger_rgba));
        assert!(
            !has_color(&ghost_only_bar.instances, danger_rgba)
                && has_color(&ghost_only_bar.instances, accent_fill_rgba),
            "ghost-only filter bar must render accent Launch badge"
        );
        assert!(
            !has_color(&ghost_with_weak_matches_bar.instances, danger_rgba)
                && has_color(&ghost_with_weak_matches_bar.instances, accent_fill_rgba),
            "ghost + weak window matches (matched_count > 0 && ghost_count > 0) must still render accent Launch badge"
        );
        assert!(
            !has_color(&normal_match_bar.instances, accent_fill_rgba),
            "normal match bar without ghosts must not use Launch accent pill fill"
        );

        // WindowLabelSpec::origin_badge and stash_status invalidate cache keys, rasterize cleanly
        // into the shared atlas, and clip strictly inside narrow 160px cells.
        let plain_label = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(7),
                title: "Firefox".to_owned(),
                app_id: "firefox".to_owned(),
                badge: None,
                origin_badge: None,
                stash_status: None,
                max_width: 260,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            },
            &tokens,
            1,
        );
        let tagged_label = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(7),
                title: "Firefox".to_owned(),
                app_id: "firefox".to_owned(),
                badge: None,
                origin_badge: Some("WS 2 · DP-2".to_owned()),
                stash_status: None,
                max_width: 260,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            },
            &tokens,
            1,
        );
        let rasterized_before_stash = engine.glyph_atlas().rasterized();
        let frozen_label = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(7),
                title: "Very Long Document Window Title Inside Narrow Card".to_owned(),
                app_id: "org.mozilla.firefox".to_owned(),
                badge: Some("Float".to_owned()),
                origin_badge: Some("STASH".to_owned()),
                stash_status: Some(StashSuspendState::ProcessFrozen),
                max_width: 160,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            },
            &tokens,
            1,
        );
        let suspended_label = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(7),
                title: "Very Long Document Window Title Inside Narrow Card".to_owned(),
                app_id: "org.mozilla.firefox".to_owned(),
                badge: Some("Float".to_owned()),
                origin_badge: Some("STASH".to_owned()),
                stash_status: Some(StashSuspendState::WaylandSuspended),
                max_width: 160,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            },
            &tokens,
            1,
        );
        let active_stash_label = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(7),
                title: "Very Long Document Window Title Inside Narrow Card".to_owned(),
                app_id: "org.mozilla.firefox".to_owned(),
                badge: Some("Float".to_owned()),
                origin_badge: Some("STASH".to_owned()),
                stash_status: Some(StashSuspendState::StashedExempt),
                max_width: 160,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            },
            &tokens,
            1,
        );
        assert_ne!(tagged_label.cache_key, plain_label.cache_key);
        assert_ne!(frozen_label.cache_key, suspended_label.cache_key);
        assert_ne!(frozen_label.cache_key, active_stash_label.cache_key);
        assert_ne!(suspended_label.cache_key, active_stash_label.cache_key);
        assert!(
            tagged_label.instances.len() > plain_label.instances.len(),
            "origin_badge must emit additional Rune instances in the subtitle row"
        );
        assert!(
            engine.glyph_atlas().rasterized() > rasterized_before_stash,
            "label stash_status chips must rasterize glyphs and icons into the shared atlas"
        );
        // Every instance in the narrow 160px pill must stay clipped within pill bounds.
        let max_x = frozen_label.width as f32 + 1.0;
        let max_y = frozen_label.height as f32 + 1.0;
        for inst in &frozen_label.instances {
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
                "narrow 160px label with origin_badge + stash_status escaped pill bounds ({}x{}): rect={:?} clip={:?}",
                frozen_label.width,
                frozen_label.height,
                inst.rect,
                inst.clip
            );
        }
    }
}
