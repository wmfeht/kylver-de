//! CPU-only Rune Server-Side Decoration (SSD) instance builder and per-window dirty cache.
//!
//! [`SsdSceneBuilder`] runs a single shared [`rune::Runtime`] configured with
//! [`FontSmoothing::Off`] and transparent root background so `kylver-ssd` remains 100% safe,
//! CPU-only, and free of any Vulkan / `wgpu` / Smithay initialization. Compiled 128-byte
//! [`rune::render::Instance`] slices and the shared `R8` [`rune::text::Atlas`] are borrowed via
//! [`SsdFrameOutput`] (or [`SsdSceneBuilder::sync_window`] + [`SsdSceneBuilder::atlas`]) for
//! direct submission inside `kylver-gpu`'s single-pass `rune::render::Renderer`.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};

use kylver_core::{DecorationStyle, WindowId};
use kylver_kit::panel_ui::scale_text_style;
use kylver_kit::{IconName, KylverLook, icon_el, resolve_app_icon};
use kylver_tokens::SemanticTokens;
use rune::render::Instance;
use rune::text::{ATLAS_SIZE, Atlas};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, row, spacer, text};

use crate::hit_test::{SsdHitZone, compute_tab_strip_layout, compute_titlebar_layout};
use crate::policy::{SsdMetrics, SsdTabItem, SsdWindowSpec, SsdWindowState};

/// Borrowed compiled SSD draw instances and shared `R8` glyph atlas state for a single window.
///
/// Consumed directly by `kylver-gpu` inside the compositor's unified `rune::render::Renderer`
/// pass with zero GPU initialization inside `kylver-ssd`.
#[derive(Clone, Copy)]
pub struct SsdFrameOutput<'a> {
    /// Compiled 128-byte Rune draw instances in window-local logical coordinates.
    pub instances: &'a [Instance],
    /// Shared CPU-rasterized `R8` glyph & SVG icon atlas.
    pub atlas: &'a Atlas,
    /// Pending dirty `R8` atlas row range `(y_start, y_end)` awaiting GPU upload, if any.
    pub atlas_dirty: Option<(u32, u32)>,
}

impl fmt::Debug for SsdFrameOutput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SsdFrameOutput")
            .field("instance_count", &self.instances.len())
            .field("atlas_bytes", &self.atlas.data.len())
            .field("atlas_dirty", &self.atlas_dirty)
            .finish()
    }
}

/// Dirty-tracking cache signature for a single window's compiled SSD instance stream.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SsdCacheKey {
    style: DecorationStyle,
    state: SsdWindowState,
    width_px: u32,
    height_px: u32,
    title: String,
    app_id: String,
    is_floating: bool,
    is_maximized: bool,
    hovered_zone: Option<SsdHitZone>,
    tabs_hash: u64,
    theme_revision: u64,
    scale_bits: u32,
}

impl SsdCacheKey {
    fn from_spec(
        spec: &SsdWindowSpec,
        width_px: u32,
        height_px: u32,
        theme_revision: u64,
        scale: f32,
    ) -> Self {
        Self {
            style: spec.style,
            state: spec.state,
            width_px,
            height_px,
            title: spec.title.clone(),
            app_id: spec.app_id.clone(),
            is_floating: spec.is_floating,
            is_maximized: spec.is_maximized,
            hovered_zone: spec.hovered_zone,
            tabs_hash: hash_tabs(&spec.tabs),
            theme_revision,
            scale_bits: scale.to_bits(),
        }
    }
}

struct CachedWindowSsd {
    key: SsdCacheKey,
    instances: Vec<Instance>,
}

/// Internal Rune view model updated on cache misses only.
struct SsdViewState {
    style: DecorationStyle,
    state: SsdWindowState,
    width: f32,
    height: f32,
    title: String,
    app_id: String,
    is_floating: bool,
    is_maximized: bool,
    tabs: Vec<SsdTabItem>,
    hovered_zone: Option<SsdHitZone>,
    metrics: SsdMetrics,
    look: KylverLook,
}

impl Default for SsdViewState {
    fn default() -> Self {
        let tokens = SemanticTokens::dark_default();
        Self {
            style: DecorationStyle::None,
            state: SsdWindowState::Normal,
            width: 1.0,
            height: 1.0,
            title: String::new(),
            app_id: String::new(),
            is_floating: false,
            is_maximized: false,
            tabs: Vec::new(),
            hovered_zone: None,
            metrics: SsdMetrics::from_tokens(&tokens),
            look: KylverLook::from_tokens(&tokens),
        }
    }
}

/// CPU-only Rune SSD layout engine and per-window [`Instance`] cache.
///
/// Unchanged windows return their cached `&[Instance]` slice immediately without running Rune
/// layout, text shaping, or icon rasterization.
pub struct SsdSceneBuilder {
    runtime: Runtime<SsdViewState>,
    scale: f32,
    cache: HashMap<WindowId, CachedWindowSsd>,
    max_seen_atlas_row: u32,
    last_atlas_height: u32,
    last_atlas_resets: u64,
    cache_hits: u64,
    cache_misses: u64,
}

impl fmt::Debug for SsdSceneBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SsdSceneBuilder")
            .field("scale", &self.scale)
            .field("cached_windows", &self.cache.len())
            .field("max_seen_atlas_row", &self.max_seen_atlas_row)
            .field("atlas_dirty", &self.runtime.text.atlas.dirty)
            .field("cache_hits", &self.cache_hits)
            .field("cache_misses", &self.cache_misses)
            .finish()
    }
}

impl Default for SsdSceneBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl SsdSceneBuilder {
    /// Creates a new CPU-only [`SsdSceneBuilder`] at `1.0` logical output scale with
    /// [`FontSmoothing::Off`].
    #[must_use]
    pub fn new() -> Self {
        Self::with_scale(1.0)
    }

    /// Creates a new CPU-only [`SsdSceneBuilder`] at the given logical output `scale` with
    /// [`FontSmoothing::Off`].
    #[must_use]
    pub fn with_scale(scale: f32) -> Self {
        let safe_scale = sanitize_scale(scale);
        let mut runtime = Runtime::new(
            SsdViewState::default(),
            build_ssd_view,
            (1.0, 1.0),
            Env::new(true, safe_scale),
        );
        // Enforce 100% CPU-side rasterization with transparent root backdrop.
        runtime.set_font_smoothing(FontSmoothing::Off);
        runtime.set_transparent(true);
        let last_atlas_resets = runtime.text.atlas.resets();

        Self {
            runtime,
            scale: safe_scale,
            cache: HashMap::new(),
            max_seen_atlas_row: 0,
            last_atlas_height: 0,
            last_atlas_resets,
            cache_hits: 0,
            cache_misses: 0,
        }
    }

    /// Returns the active output scale factor used when rasterizing text and vector icons.
    #[must_use]
    pub const fn scale(&self) -> f32 {
        self.scale
    }

    /// Updates the logical output scale factor, invalidating cached per-window instances when the
    /// scale changes.
    pub fn set_scale(&mut self, scale: f32) {
        let safe_scale = sanitize_scale(scale);
        if (self.scale - safe_scale).abs() < 0.001 {
            return;
        }
        self.scale = safe_scale;
        self.cache.clear();
    }

    /// Returns the active [`FontSmoothing`] mode (always [`FontSmoothing::Off`]).
    #[must_use]
    pub fn font_smoothing(&self) -> FontSmoothing {
        self.runtime.font_smoothing()
    }

    /// Returns the cumulative number of per-window cache hits (zero Rune relayout work).
    #[must_use]
    pub const fn cache_hits(&self) -> u64 {
        self.cache_hits
    }

    /// Returns the cumulative number of per-window cache misses that rebuilt SSD instances.
    #[must_use]
    pub const fn cache_misses(&self) -> u64 {
        self.cache_misses
    }

    /// Returns the number of windows currently tracked in the per-window instance cache.
    #[must_use]
    pub fn cached_window_count(&self) -> usize {
        self.cache.len()
    }

    /// Returns the cached [`Instance`] slice for `id`, if synchronized.
    #[must_use]
    pub fn cached_instances(&self, id: WindowId) -> Option<&[Instance]> {
        self.cache.get(&id).map(|entry| entry.instances.as_slice())
    }

    /// Returns a borrowed [`SsdFrameOutput`] for a previously synchronized window `id`.
    #[must_use]
    pub fn frame_output(&self, id: WindowId) -> Option<SsdFrameOutput<'_>> {
        let entry = self.cache.get(&id)?;
        Some(SsdFrameOutput {
            instances: entry.instances.as_slice(),
            atlas: &self.runtime.text.atlas,
            atlas_dirty: normalized_dirty(self.runtime.text.atlas.dirty),
        })
    }

    /// Synchronizes `spec` with the per-window dirty cache and returns a borrowed
    /// [`SsdFrameOutput`] combining the compiled instances and shared atlas state.
    pub fn build_frame_output(
        &mut self,
        spec: &SsdWindowSpec,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> SsdFrameOutput<'_> {
        let _ = self.sync_window(spec, tokens, theme_revision);
        let instances = self
            .cache
            .get(&spec.window_id)
            .map_or(&[][..], |entry| entry.instances.as_slice());
        SsdFrameOutput {
            instances,
            atlas: &self.runtime.text.atlas,
            atlas_dirty: normalized_dirty(self.runtime.text.atlas.dirty),
        }
    }

    /// Synchronizes `spec` into the per-window SSD instance cache and returns its compiled
    /// [`Instance`] slice.
    ///
    /// - Returns `&[]` immediately for [`DecorationStyle::None`] or zero-sized rects without
    ///   running Rune layout.
    /// - When the window's dirty signature `(style, state, width_px, height_px, title, app_id,
    ///   is_floating, is_maximized, hovered_zone, tabs_hash, theme_revision, scale)` is unchanged,
    ///   returns the cached slice with **zero** Rune layout or text-shaping work.
    pub fn sync_window(
        &mut self,
        spec: &SsdWindowSpec,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> &[Instance] {
        let width_px = quantize_px(spec.pose.rect.width);
        let height_px = quantize_px(spec.pose.rect.height);
        let key = SsdCacheKey::from_spec(spec, width_px, height_px, theme_revision, self.scale);

        let is_hit = self
            .cache
            .get(&spec.window_id)
            .is_some_and(|entry| entry.key == key);

        if is_hit {
            self.cache_hits = self.cache_hits.saturating_add(1);
        } else {
            self.cache_misses = self.cache_misses.saturating_add(1);
            let instances =
                if spec.style == DecorationStyle::None || width_px == 0 || height_px == 0 {
                    Vec::new()
                } else {
                    self.render_window_instances(spec, tokens, width_px as f32, height_px as f32)
                };
            self.cache
                .insert(spec.window_id, CachedWindowSsd { key, instances });
        }

        self.cache
            .get(&spec.window_id)
            .map_or(&[][..], |entry| entry.instances.as_slice())
    }

    /// Removes cached SSD instances for a closed/unmapped window.
    pub fn remove_window(&mut self, id: WindowId) {
        self.cache.remove(&id);
    }

    /// Retains only cached windows for which `keep(window_id)` returns `true`.
    pub fn retain_windows(&mut self, mut keep: impl FnMut(WindowId) -> bool) {
        self.cache.retain(|&id, _| keep(id));
    }

    /// Returns a shared reference to the CPU-rasterized `R8` glyph & icon [`Atlas`].
    #[must_use]
    pub const fn atlas(&self) -> &Atlas {
        &self.runtime.text.atlas
    }

    /// Returns a mutable reference to the shared [`Atlas`] for direct submission to
    /// `rune::render::Renderer::prepare_lists`.
    pub const fn atlas_mut(&mut self) -> &mut Atlas {
        &mut self.runtime.text.atlas
    }

    /// Takes and clears the pending dirty `R8` glyph atlas row range `(y_start, y_end)`.
    pub fn take_atlas_dirty(&mut self) -> Option<(u32, u32)> {
        normalized_dirty(self.runtime.text.atlas.dirty.take())
    }

    /// Invalidates all cached per-window instances and marks the populated `R8` glyph atlas for
    /// full re-upload (called after `GPU_LOST` recovery or theme reload).
    pub fn invalidate_all(&mut self) {
        self.cache.clear();
        self.runtime.text.atlas.invalidate();
        let atlas_height = current_atlas_height(&self.runtime.text.atlas);
        let populated = self.max_seen_atlas_row.min(atlas_height);
        self.runtime.text.atlas.dirty = (populated > 0).then_some((0, populated));
    }

    fn render_window_instances(
        &mut self,
        spec: &SsdWindowSpec,
        tokens: &SemanticTokens,
        width: f32,
        height: f32,
    ) -> Vec<Instance> {
        let metrics = SsdMetrics::from_tokens(tokens);
        let look = KylverLook::from_tokens_with_focus(tokens, spec.state.is_active());

        self.runtime.set_viewport((width, height), self.scale);
        self.runtime.update_if(|state, tx| {
            tx.settle();
            state.style = spec.style;
            state.state = spec.state;
            state.width = width;
            state.height = height;
            state.title.clone_from(&spec.title);
            state.app_id.clone_from(&spec.app_id);
            state.is_floating = spec.is_floating;
            state.is_maximized = spec.is_maximized;
            state.tabs.clone_from(&spec.tabs);
            state.hovered_zone = spec.hovered_zone;
            state.metrics = metrics;
            state.look = look;
            true
        });

        let _animating = self.runtime.frame(0.0);
        self.sync_atlas_dirty_bounds();
        self.runtime.instances.clone()
    }

    fn sync_atlas_dirty_bounds(&mut self) {
        let atlas = &mut self.runtime.text.atlas;
        let atlas_height = current_atlas_height(atlas);
        let current_resets = atlas.resets();
        let mut force_full = false;

        if current_resets != self.last_atlas_resets {
            self.last_atlas_resets = current_resets;
            self.max_seen_atlas_row = 0;
            force_full = true;
        }

        if let Some((_, y1)) = atlas.dirty {
            self.max_seen_atlas_row = self.max_seen_atlas_row.max(y1).min(atlas_height);
        }

        if atlas_height > self.last_atlas_height && self.last_atlas_height > 0 {
            force_full = true;
        }
        self.last_atlas_height = atlas_height;

        if force_full && self.max_seen_atlas_row > 0 {
            atlas.dirty = Some((0, self.max_seen_atlas_row.min(atlas_height)));
        }
    }
}

fn build_ssd_view(state: &SsdViewState, _cx: &mut Cx<SsdViewState>) -> El {
    match state.style {
        DecorationStyle::None => el().w(state.width).h(state.height),
        DecorationStyle::TilingBorder => build_tiling_border_view(state),
        DecorationStyle::FloatingTitlebar => build_floating_titlebar_view(state),
        DecorationStyle::TabStrip => build_tab_strip_view(state),
    }
}

fn border_color_for_state(state: SsdWindowState, look: &KylverLook) -> Color {
    match state {
        SsdWindowState::Normal => look.border_subtle,
        SsdWindowState::Focused => look.border_accent,
        SsdWindowState::Grabbed => look.text_warning,
        SsdWindowState::DropTarget => look.text_success,
    }
}

fn build_tiling_border_view(state: &SsdViewState) -> El {
    let bw = state.metrics.border_width(state.state);
    let border_color = border_color_for_state(state.state, &state.look);

    el().w(state.width)
        .h(state.height)
        .radius(state.metrics.outer_radius)
        .fill(Color::TRANSPARENT)
        .border(bw, border_color)
}

fn build_floating_titlebar_view(state: &SsdViewState) -> El {
    let look = &state.look;
    let metrics = &state.metrics;
    let bw = metrics.border_width(state.state);
    let border_color = border_color_for_state(state.state, look);
    let layout = compute_titlebar_layout(state.width, state.state, metrics);

    let header_bg = if state.state.is_active() {
        look.bg_bar
    } else {
        look.bg_raised
    };
    let title_color = if state.state.is_active() {
        look.text_strong
    } else {
        look.text_muted
    };
    let accent_dot_color = match state.state {
        SsdWindowState::Normal => look.border_base,
        SsdWindowState::Focused => look.accent,
        SsdWindowState::Grabbed => look.text_warning,
        SsdWindowState::DropTarget => look.text_success,
    };

    let display_title = resolve_window_title(&state.title, &state.app_id);
    let app_icon = resolve_app_icon("", &state.app_id, display_title, false, false, false);
    let title_font = scale_text_style(
        TextStyle {
            size: 12.0,
            weight: if state.state.is_active() {
                600.0
            } else {
                500.0
            },
            ..look.kit.ty.ui
        }
        .lh(16.0),
        look.font_scale(),
    );

    let mut header_row = row()
        .w_full()
        .h((metrics.titlebar_height - 1.0).max(1.0))
        .px(metrics.header_padding_x)
        .gap(metrics.button_gap)
        .items_center()
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .gap(6.0)
                .items_center()
                .child(el().size(6.0, 6.0).radius(3.0).fill(accent_dot_color))
                .child(icon_el(
                    app_icon.name,
                    13.0,
                    if state.state.is_active() {
                        look.text_accent
                    } else {
                        look.text_muted
                    },
                ))
                .child(
                    text(display_title)
                        .font(title_font)
                        .color(title_color)
                        .truncate(),
                ),
        );

    let mut buttons_row = row().gap(metrics.button_gap).items_center();
    let mut has_any_button = false;

    if let Some(rect) = layout.float_button {
        has_any_button = true;
        let hovered = state.hovered_zone == Some(SsdHitZone::ButtonFloat);
        let icon_name = if state.is_floating {
            IconName::Pin
        } else {
            IconName::LayoutFloating
        };
        buttons_row = buttons_row.child(build_titlebar_button(
            rect.width,
            metrics.button_radius,
            icon_name,
            hovered,
            false,
            look,
        ));
    }

    if let Some(rect) = layout.maximize_button {
        has_any_button = true;
        let hovered = state.hovered_zone == Some(SsdHitZone::ButtonMaximize);
        let icon_name = if state.is_maximized {
            IconName::Restore
        } else {
            IconName::Maximize
        };
        buttons_row = buttons_row.child(build_titlebar_button(
            rect.width,
            metrics.button_radius,
            icon_name,
            hovered,
            false,
            look,
        ));
    }

    if let Some(rect) = layout.close_button {
        has_any_button = true;
        let hovered = state.hovered_zone == Some(SsdHitZone::ButtonClose);
        buttons_row = buttons_row.child(build_titlebar_button(
            rect.width,
            metrics.button_radius,
            IconName::Close,
            hovered,
            true,
            look,
        ));
    }

    if has_any_button {
        header_row = header_row.child(buttons_row);
    }

    let header_block = col()
        .w_full()
        .h(metrics.titlebar_height)
        .fill(header_bg)
        .child(header_row)
        .child(el().w_full().h(1.0).fill(look.border_subtle));

    col()
        .w(state.width)
        .h(state.height)
        .radius(metrics.outer_radius)
        .fill(Color::TRANSPARENT)
        .border(bw, border_color)
        .child(header_block)
        .child(spacer())
}

fn build_titlebar_button(
    size: f32,
    radius: f32,
    icon_name: IconName,
    hovered: bool,
    danger: bool,
    look: &KylverLook,
) -> El {
    let (bg, icon_color, border) = if hovered {
        if danger {
            (
                look.kit.alpha(look.border_danger, 0.25),
                look.text_danger,
                Some(look.border_danger),
            )
        } else {
            (look.kit.c.hover, look.text_strong, None)
        }
    } else {
        (Color::TRANSPARENT, look.text_muted, None)
    };

    let mut btn = el()
        .size(size, size)
        .center()
        .radius(radius)
        .fill(bg)
        .child(icon_el(
            icon_name,
            (size * 0.55).clamp(10.0, 14.0),
            icon_color,
        ));
    if let Some(border_color) = border {
        btn = btn.border(1.0, border_color);
    }
    btn
}

fn build_tab_strip_view(state: &SsdViewState) -> El {
    let look = &state.look;
    let metrics = &state.metrics;
    let bw = metrics.border_width(state.state);
    let border_color = border_color_for_state(state.state, look);

    let fallback_tab;
    let tabs: &[SsdTabItem] = if state.tabs.is_empty() {
        fallback_tab = [SsdTabItem {
            window_id: WindowId(0),
            title: resolve_window_title(&state.title, &state.app_id).to_owned(),
            app_id: state.app_id.clone(),
            active: true,
            focused: state.state.is_active(),
        }];
        &fallback_tab
    } else {
        &state.tabs
    };

    let slots = compute_tab_strip_layout(state.width, state.state, tabs.len(), metrics);
    let tab_font_active = scale_text_style(
        TextStyle {
            size: 11.5,
            weight: 600.0,
            ..look.kit.ty.ui
        }
        .lh(15.0),
        look.font_scale(),
    );
    let tab_font_inactive = scale_text_style(
        TextStyle {
            size: 11.5,
            weight: 400.0,
            ..look.kit.ty.ui
        }
        .lh(15.0),
        look.font_scale(),
    );

    let mut tabs_row = row()
        .w_full()
        .h((metrics.tab_strip_height - 1.0).max(1.0))
        .px(metrics.header_padding_x)
        .gap(metrics.tab_gap)
        .items_center();

    for (tab, slot) in tabs.iter().zip(slots.iter()) {
        let hovered_tab = state.hovered_zone == Some(SsdHitZone::TabSelect(slot.index));
        let hovered_close = state.hovered_zone == Some(SsdHitZone::TabClose(slot.index));

        let pill_bg = if tab.active {
            look.bg_elevated
        } else if hovered_tab {
            look.kit.c.hover
        } else {
            Color::TRANSPARENT
        };
        let label_color = if tab.active {
            look.text_strong
        } else if hovered_tab {
            look.text_base
        } else {
            look.text_muted
        };
        let indicator_color = if tab.active && (tab.focused || state.state.is_active()) {
            look.accent
        } else if tab.active {
            look.border_base
        } else {
            Color::TRANSPARENT
        };

        let tab_label = resolve_window_title(&tab.title, &tab.app_id);
        let tab_icon = resolve_app_icon("", &tab.app_id, tab_label, false, false, false);

        let pill_px = if tab.active { 3.0 } else { 4.0 };
        let mut pill_content = row()
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .px(pill_px)
            .gap(4.0)
            .items_center()
            .child(
                row()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(5.0)
                    .items_center()
                    .child(icon_el(
                        tab_icon.name,
                        12.0,
                        if tab.active {
                            look.text_accent
                        } else {
                            look.text_muted
                        },
                    ))
                    .child(
                        text(tab_label)
                            .font(if tab.active {
                                tab_font_active
                            } else {
                                tab_font_inactive
                            })
                            .color(label_color)
                            .truncate(),
                    ),
            );

        if let Some(close_rect) = slot.close_button {
            let (close_bg, close_fg) = if hovered_close {
                (look.kit.alpha(look.border_danger, 0.25), look.text_danger)
            } else {
                (Color::TRANSPARENT, look.text_muted)
            };
            pill_content = pill_content.child(
                el().size(close_rect.width, close_rect.height)
                    .center()
                    .radius(metrics.button_radius)
                    .fill(close_bg)
                    .child(icon_el(IconName::Close, 10.0, close_fg)),
            );
        }

        let mut pill = col()
            .w(slot.rect.width.max(1.0))
            .h(slot.rect.height.max(1.0))
            .radius(metrics.button_radius)
            .fill(pill_bg)
            .child(el().w_full().h(2.0).fill(indicator_color))
            .child(pill_content);

        if tab.active {
            pill = pill.border(1.0, look.border_subtle);
        }

        tabs_row = tabs_row.child(pill);
    }

    let strip_block = col()
        .w_full()
        .h(metrics.tab_strip_height)
        .fill(look.bg_raised)
        .child(tabs_row)
        .child(el().w_full().h(1.0).fill(look.border_subtle));

    col()
        .w(state.width)
        .h(state.height)
        .radius(metrics.outer_radius)
        .fill(Color::TRANSPARENT)
        .border(bw, border_color)
        .child(strip_block)
        .child(spacer())
}

fn resolve_window_title<'a>(title: &'a str, app_id: &'a str) -> &'a str {
    let trimmed_title = title.trim();
    if !trimmed_title.is_empty() {
        return trimmed_title;
    }
    let trimmed_app = app_id.trim();
    if !trimmed_app.is_empty() {
        return trimmed_app;
    }
    "Window"
}

fn hash_tabs(tabs: &[SsdTabItem]) -> u64 {
    let mut hasher = DefaultHasher::new();
    tabs.hash(&mut hasher);
    hasher.finish()
}

fn quantize_px(val: f32) -> u32 {
    if val.is_finite() && val > 0.0 {
        val.round().clamp(0.0, 16_384.0) as u32
    } else {
        0
    }
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 8.0)
    } else {
        1.0
    }
}

fn current_atlas_height(atlas: &Atlas) -> u32 {
    u32::try_from(atlas.data.len() / (ATLAS_SIZE as usize)).unwrap_or(ATLAS_SIZE)
}

fn normalized_dirty(dirty: Option<(u32, u32)>) -> Option<(u32, u32)> {
    dirty.filter(|&(y0, y1)| y1 > y0)
}

#[cfg(test)]
mod tests {
    use kylver_core::{Anchor, Rect, WindowPose};

    use super::*;

    fn floating_spec(id: u64, title: &str) -> SsdWindowSpec {
        SsdWindowSpec {
            window_id: WindowId(id),
            title: title.to_owned(),
            app_id: "ghostty".to_owned(),
            style: DecorationStyle::FloatingTitlebar,
            state: SsdWindowState::Focused,
            is_floating: true,
            is_maximized: false,
            pose: WindowPose {
                rect: Rect::new(100.0, 80.0, 480.0, 320.0),
                scale: 1.0,
                anchor: Anchor { x: 0.5, y: 0.5 },
                rotation: 0.0,
                z_index: 100,
                opacity: 1.0,
                decorations: DecorationStyle::FloatingTitlebar,
            },
            tabs: Vec::new(),
            hovered_zone: None,
        }
    }

    #[test]
    fn builder_enforces_cpu_only_font_smoothing_off() {
        let builder = SsdSceneBuilder::new();
        assert_eq!(builder.font_smoothing(), FontSmoothing::Off);
        assert_eq!(builder.scale(), 1.0);
        assert_eq!(builder.cached_window_count(), 0);
        assert_eq!(builder.cache_hits(), 0);
        assert_eq!(builder.cache_misses(), 0);
    }

    #[test]
    fn generates_instances_for_decorated_styles_and_zero_for_none() {
        let mut builder = SsdSceneBuilder::new();
        let tokens = SemanticTokens::dark_default();

        // DecorationStyle::None emits zero instances without running Rune layout.
        let mut none_spec = floating_spec(1, "Fullscreen Game");
        none_spec.style = DecorationStyle::None;
        let none_instances = builder.sync_window(&none_spec, &tokens, 1);
        assert!(none_instances.is_empty());
        assert_eq!(builder.take_atlas_dirty(), None);

        // TilingBorder emits non-empty border instances across all focus/grab/drop states.
        for (idx, state) in [
            SsdWindowState::Normal,
            SsdWindowState::Focused,
            SsdWindowState::Grabbed,
            SsdWindowState::DropTarget,
        ]
        .into_iter()
        .enumerate()
        {
            let mut tiled = floating_spec(10 + idx as u64, "Tiled");
            tiled.style = DecorationStyle::TilingBorder;
            tiled.state = state;
            tiled.is_floating = false;
            let inst = builder.sync_window(&tiled, &tokens, 1);
            assert!(
                !inst.is_empty(),
                "TilingBorder ({state:?}) must emit at least one Rune instance"
            );
        }

        // FloatingTitlebar emits rich instances (frame, header, title glyphs, Lucide icons)
        // and populates the shared R8 glyph/icon atlas.
        let float_spec = floating_spec(20, "Kylver Editor");
        let output = builder.build_frame_output(&float_spec, &tokens, 1);
        assert!(
            output.instances.len() >= 5,
            "FloatingTitlebar should emit frame, header, text, and icon instances (got {})",
            output.instances.len()
        );
        let dirty = output
            .atlas_dirty
            .expect("FloatingTitlebar text and SVG icons must dirty the R8 atlas");
        assert!(dirty.1 > dirty.0);
        assert!(
            output.atlas.data.iter().any(|&px| px > 0),
            "shared R8 glyph atlas must contain non-zero rasterized coverage"
        );
        assert_eq!(builder.take_atlas_dirty(), Some(dirty));
        assert_eq!(builder.take_atlas_dirty(), None);

        // TabStrip emits non-empty instances for multi-tab groups and empty fallback tabs.
        let mut tabbed = floating_spec(30, "Workspace Stack");
        tabbed.style = DecorationStyle::TabStrip;
        tabbed.is_floating = false;
        tabbed.tabs = vec![
            SsdTabItem {
                window_id: WindowId(30),
                title: "main.rs".to_owned(),
                app_id: "nvim".to_owned(),
                active: true,
                focused: true,
            },
            SsdTabItem {
                window_id: WindowId(31),
                title: "cargo test".to_owned(),
                app_id: "foot".to_owned(),
                active: false,
                focused: false,
            },
        ];
        let tab_len = builder.sync_window(&tabbed, &tokens, 1).len();
        assert!(
            tab_len >= 5,
            "TabStrip should emit frame, strip, tab pills, text, and icons (got {tab_len})"
        );
        let frame_out = builder
            .frame_output(WindowId(30))
            .expect("synchronized window must return SsdFrameOutput");
        assert_eq!(frame_out.instances.len(), tab_len);

        // Empty tabs vector still renders a clean fallback single-tab header.
        let mut fallback_tab = floating_spec(32, "Fallback Tab");
        fallback_tab.style = DecorationStyle::TabStrip;
        let fallback_inst = builder.sync_window(&fallback_tab, &tokens, 1);
        assert!(!fallback_inst.is_empty());
    }

    #[test]
    fn caches_unchanged_windows_and_ignores_pose_translation_rotation_scale() {
        let mut builder = SsdSceneBuilder::new();
        let tokens = SemanticTokens::dark_default();
        let mut spec = floating_spec(42, "Idle Terminal");

        let first_len = builder.sync_window(&spec, &tokens, 1).len();
        assert!(first_len > 0);
        assert_eq!(builder.cache_misses(), 1);
        assert_eq!(builder.cache_hits(), 0);
        let _ = builder.take_atlas_dirty();

        // Identical spec hits cache with zero Rune relayout or atlas writes.
        let second_len = builder.sync_window(&spec, &tokens, 1).len();
        assert_eq!(second_len, first_len);
        assert_eq!(builder.cache_misses(), 1);
        assert_eq!(builder.cache_hits(), 1);
        assert_eq!(builder.take_atlas_dirty(), None);

        // Moving position, rotating, or scaling WindowPose keeps window-local SSD cached.
        spec.pose.rect.x = 320.0;
        spec.pose.rect.y = 240.0;
        spec.pose.rotation = 0.25;
        spec.pose.scale = 1.25;
        let moved_len = builder.sync_window(&spec, &tokens, 1).len();
        assert_eq!(moved_len, first_len);
        assert_eq!(builder.cache_misses(), 1);
        assert_eq!(builder.cache_hits(), 2);
        assert_eq!(builder.take_atlas_dirty(), None);
    }

    #[test]
    fn invalidates_cache_on_title_hover_state_tabs_resize_and_theme_changes() {
        let mut builder = SsdSceneBuilder::new();
        let mut tokens = SemanticTokens::dark_default();
        let mut spec = floating_spec(50, "Initial Title");

        let _ = builder.sync_window(&spec, &tokens, 1);
        assert_eq!(builder.cache_misses(), 1);

        // Title change triggers rebuild.
        spec.title = "Updated Title".to_owned();
        let _ = builder.sync_window(&spec, &tokens, 1);
        assert_eq!(builder.cache_misses(), 2);

        // Hover zone change triggers rebuild (e.g. close button danger hover highlight adds
        // hover fill + danger border instances).
        let unhovered_count = builder
            .cached_instances(WindowId(50))
            .expect("cached before hover")
            .len();
        spec.hovered_zone = Some(SsdHitZone::ButtonClose);
        let hovered_count = builder.sync_window(&spec, &tokens, 1).len();
        assert_eq!(builder.cache_misses(), 3);
        assert!(
            hovered_count > unhovered_count,
            "hovering close button should emit hover background/border instances ({hovered_count} vs {unhovered_count})"
        );

        // Window state change triggers rebuild.
        spec.state = SsdWindowState::Normal;
        let _ = builder.sync_window(&spec, &tokens, 1);
        assert_eq!(builder.cache_misses(), 4);

        // Window size change triggers rebuild.
        spec.pose.rect.width = 640.0;
        let _ = builder.sync_window(&spec, &tokens, 1);
        assert_eq!(builder.cache_misses(), 5);

        // Theme revision change triggers rebuild.
        tokens.roundness = SemanticTokens::roundness_from_percent(0);
        let _ = builder.sync_window(&spec, &tokens, 2);
        assert_eq!(builder.cache_misses(), 6);

        // Tab metadata mutation triggers rebuild.
        spec.style = DecorationStyle::TabStrip;
        spec.tabs = vec![SsdTabItem {
            window_id: WindowId(50),
            title: "Tab A".to_owned(),
            app_id: "foot".to_owned(),
            active: true,
            focused: true,
        }];
        let _ = builder.sync_window(&spec, &tokens, 2);
        assert_eq!(builder.cache_misses(), 7);

        spec.tabs[0].title = "Tab B".to_owned();
        let _ = builder.sync_window(&spec, &tokens, 2);
        assert_eq!(builder.cache_misses(), 8);

        // Output scale change clears cache and rebuilds at the new scale.
        builder.set_scale(2.0);
        assert_eq!(builder.scale(), 2.0);
        assert_eq!(builder.cached_window_count(), 0);
        let scaled_len = builder.sync_window(&spec, &tokens, 2).len();
        assert!(scaled_len > 0);
        assert_eq!(builder.cache_misses(), 9);
    }

    #[test]
    fn remove_retain_and_invalidate_all_recover_cleanly_after_gpu_lost() {
        let mut builder = SsdSceneBuilder::new();
        let tokens = SemanticTokens::dark_default();

        let s1 = floating_spec(1, "Alpha");
        let s2 = floating_spec(2, "Beta");
        let s3 = floating_spec(3, "Gamma");

        let _ = builder.sync_window(&s1, &tokens, 1);
        let _ = builder.sync_window(&s2, &tokens, 1);
        let _ = builder.sync_window(&s3, &tokens, 1);
        assert_eq!(builder.cached_window_count(), 3);

        builder.remove_window(WindowId(1));
        assert_eq!(builder.cached_window_count(), 2);
        assert!(builder.cached_instances(WindowId(1)).is_none());

        builder.retain_windows(|id| id == WindowId(2));
        assert_eq!(builder.cached_window_count(), 1);
        assert!(builder.cached_instances(WindowId(2)).is_some());
        assert!(builder.cached_instances(WindowId(3)).is_none());

        // Drain dirty rows before simulating GPU_LOST.
        let initial_dirty = builder.take_atlas_dirty();
        assert!(initial_dirty.is_some());
        assert_eq!(builder.take_atlas_dirty(), None);

        // invalidate_all clears per-window caches and marks populated atlas rows for re-upload.
        builder.invalidate_all();
        assert_eq!(builder.cached_window_count(), 0);
        let reset_dirty = builder
            .take_atlas_dirty()
            .expect("invalidate_all must mark populated atlas rows for GPU_LOST re-upload");
        assert_eq!(reset_dirty.0, 0);
        assert!(reset_dirty.1 > 0);

        // Next sync rebuilds cleanly.
        let misses_before = builder.cache_misses();
        let rebuilt = builder.sync_window(&s2, &tokens, 1);
        assert!(!rebuilt.is_empty());
        assert_eq!(builder.cache_misses(), misses_before + 1);
    }
}
