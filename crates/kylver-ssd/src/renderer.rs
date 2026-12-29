// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::fmt;

use kylver_core::{DecorationStyle, WindowId};
use kylver_kit::panel_ui::scale_text_style;
use kylver_kit::{IconName, KylverLook, icon_el, readable_app_name, resolve_app_icon};
use kylver_tokens::SemanticTokens;
use rune::render::Instance;
use rune::text::{ATLAS_SIZE, Atlas};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, row, spacer, text};

use crate::hit_test::{
    SsdHitZone, TabSlotLayout, TitlebarLayout, compute_tab_strip_layout, compute_titlebar_layout,
};
use crate::policy::{
    DEFAULT_CONTROL_ICON_PX, DEFAULT_TAB_CLOSE_PAD_PX, DEFAULT_TAB_INDICATOR_PX, SsdMetrics,
    SsdTabItem, SsdWindowSpec, SsdWindowState,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SsdSyncOptions {
    pub theme_revision: u64,
    pub draw_border: bool,
    pub transparent_header_bg: bool,
}

#[derive(Clone, Copy)]
pub struct SsdFrameOutput<'a> {
    pub instances: &'a [Instance],
    pub atlas: &'a Atlas,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowSize {
    width_px: u32,
    height_px: u32,
}

impl WindowSize {
    fn is_empty(self) -> bool {
        self.width_px == 0 || self.height_px == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DecorationSignature {
    style: DecorationStyle,
    state: SsdWindowState,
    size: WindowSize,
    is_floating: bool,
    is_maximized: bool,
    draw_border: bool,
    transparent_header_bg: bool,
    hovered_zone: Option<SsdHitZone>,
    theme_revision: u64,
    scale_bits: u32,
}

impl DecorationSignature {
    fn new(spec: &SsdWindowSpec, options: SsdSyncOptions, scale: f32) -> Self {
        Self {
            style: spec.style,
            state: spec.state,
            size: WindowSize {
                width_px: quantize_px(spec.pose.rect.width),
                height_px: quantize_px(spec.pose.rect.height),
            },
            is_floating: spec.is_floating,
            is_maximized: spec.is_maximized,
            draw_border: options.draw_border,
            transparent_header_bg: options.transparent_header_bg,
            hovered_zone: spec.hovered_zone,
            theme_revision: options.theme_revision,
            scale_bits: scale.to_bits(),
        }
    }
}

struct SsdCacheKey {
    signature: DecorationSignature,
    title: String,
    app_id: String,
    tabs: Vec<SsdTabItem>,
}

impl SsdCacheKey {
    fn matches(&self, spec: &SsdWindowSpec, signature: DecorationSignature) -> bool {
        self.signature == signature
            && self.title == spec.title
            && self.app_id == spec.app_id
            && self.tabs == spec.tabs
    }

    fn from_spec(spec: &SsdWindowSpec, signature: DecorationSignature) -> Self {
        Self {
            signature,
            title: spec.title.clone(),
            app_id: spec.app_id.clone(),
            tabs: spec.tabs.clone(),
        }
    }
}

struct CachedWindowSsd {
    key: SsdCacheKey,
    instances: Vec<Instance>,
    revision: u64,
}

struct SsdViewState {
    style: DecorationStyle,
    state: SsdWindowState,
    width: f32,
    height: f32,
    title: String,
    app_id: String,
    is_floating: bool,
    is_maximized: bool,
    draw_border: bool,
    transparent_header_bg: bool,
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
            draw_border: true,
            transparent_header_bg: false,
            tabs: Vec::new(),
            hovered_zone: None,
            metrics: SsdMetrics::from_tokens(&tokens),
            look: KylverLook::from_tokens(&tokens),
        }
    }
}

pub struct SsdSceneBuilder {
    runtime: Runtime<SsdViewState>,
    scale: f32,
    cache: HashMap<WindowId, CachedWindowSsd>,
    max_seen_atlas_row: u32,
    last_atlas_height: u32,
    last_atlas_resets: u64,
    cache_hits: u64,
    cache_misses: u64,
    next_revision: u64,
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
    #[must_use]
    pub fn new() -> Self {
        Self::with_scale(1.0)
    }

    #[must_use]
    pub fn with_scale(scale: f32) -> Self {
        let safe_scale = sanitize_scale(scale);
        let mut runtime = Runtime::new(
            SsdViewState::default(),
            build_ssd_view,
            (1.0, 1.0),
            Env::new(true, safe_scale),
        );
        // Enforce 100% CPU-side rasterization with transparent root backdrop and pre-flattened
        // window-space instances for the compositor SSD renderer.
        runtime.set_font_smoothing(FontSmoothing::Off);
        runtime.set_transparent(true);
        runtime.set_spatial_nodes_enabled(false);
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
            next_revision: 1,
        }
    }

    #[must_use]
    pub const fn scale(&self) -> f32 {
        self.scale
    }

    pub fn set_scale(&mut self, scale: f32) {
        let safe_scale = sanitize_scale(scale);
        if (self.scale - safe_scale).abs() < 0.001 {
            return;
        }
        self.scale = safe_scale;
        self.cache.clear();
    }

    #[must_use]
    pub fn font_smoothing(&self) -> FontSmoothing {
        self.runtime.font_smoothing()
    }

    #[must_use]
    pub const fn cache_hits(&self) -> u64 {
        self.cache_hits
    }

    #[must_use]
    pub const fn cache_misses(&self) -> u64 {
        self.cache_misses
    }

    #[must_use]
    pub fn cached_window_count(&self) -> usize {
        self.cache.len()
    }

    #[must_use]
    pub fn cached_instances(&self, id: WindowId) -> Option<&[Instance]> {
        self.cache.get(&id).map(|entry| entry.instances.as_slice())
    }

    #[must_use]
    pub fn window_revision(&self, window_id: WindowId) -> Option<u64> {
        self.cache.get(&window_id).map(|entry| entry.revision)
    }

    #[must_use]
    pub fn frame_output(&self, id: WindowId) -> Option<SsdFrameOutput<'_>> {
        let entry = self.cache.get(&id)?;
        Some(SsdFrameOutput {
            instances: entry.instances.as_slice(),
            atlas: &self.runtime.text.atlas,
            atlas_dirty: normalized_dirty(self.runtime.text.atlas.dirty),
        })
    }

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

    pub fn sync_window(
        &mut self,
        spec: &SsdWindowSpec,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> &[Instance] {
        self.sync_window_with_revision(spec, tokens, theme_revision)
            .0
    }

    pub fn sync_window_with_revision(
        &mut self,
        spec: &SsdWindowSpec,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) -> (&[Instance], u64) {
        self.sync_window_with_options(
            spec,
            tokens,
            SsdSyncOptions {
                theme_revision,
                draw_border: true,
                transparent_header_bg: false,
            },
        )
    }

    pub fn sync_window_with_options(
        &mut self,
        spec: &SsdWindowSpec,
        tokens: &SemanticTokens,
        options: SsdSyncOptions,
    ) -> (&[Instance], u64) {
        // Evict all cached windows immediately if the shared atlas reset since the last sync so
        // no window can ever serve stale glyph UVs pointing into a wiped atlas.
        let current_resets = self.runtime.text.atlas.resets();
        if current_resets != self.last_atlas_resets {
            self.last_atlas_resets = current_resets;
            self.max_seen_atlas_row = 0;
            self.cache.clear();
        }

        let signature = DecorationSignature::new(spec, options, self.scale);
        let is_hit = self
            .cache
            .get(&spec.window_id)
            .is_some_and(|entry| entry.key.matches(spec, signature));

        if is_hit {
            self.cache_hits = self.cache_hits.saturating_add(1);
        } else {
            self.cache_misses = self.cache_misses.saturating_add(1);
            let skip = spec.style == DecorationStyle::None
                || (!options.draw_border && spec.style == DecorationStyle::TilingBorder)
                || signature.size.is_empty();
            let instances = if skip {
                Vec::new()
            } else {
                self.render_window_instances(
                    spec,
                    tokens,
                    (
                        signature.size,
                        options.draw_border,
                        options.transparent_header_bg,
                    ),
                )
            };
            let key = SsdCacheKey::from_spec(spec, signature);
            let revision = self.next_revision;
            self.next_revision = self.next_revision.wrapping_add(1).max(1);
            self.cache.insert(
                spec.window_id,
                CachedWindowSsd {
                    key,
                    instances,
                    revision,
                },
            );
        }

        self.cache
            .get(&spec.window_id)
            .map_or((&[][..], 0), |entry| {
                (entry.instances.as_slice(), entry.revision)
            })
    }

    pub fn remove_window(&mut self, id: WindowId) {
        self.cache.remove(&id);
    }

    pub fn retain_windows(&mut self, mut keep: impl FnMut(WindowId) -> bool) {
        self.cache.retain(|&id, _| keep(id));
    }

    #[must_use]
    pub const fn atlas(&self) -> &Atlas {
        &self.runtime.text.atlas
    }

    pub const fn atlas_mut(&mut self) -> &mut Atlas {
        &mut self.runtime.text.atlas
    }

    pub fn take_atlas_dirty(&mut self) -> Option<(u32, u32)> {
        normalized_dirty(self.runtime.text.atlas.dirty.take())
    }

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
        target: (WindowSize, bool, bool),
    ) -> Vec<Instance> {
        let (size, draw_border, transparent_header_bg) = target;
        let width = size.width_px as f32;
        let height = size.height_px as f32;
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
            state.draw_border = draw_border;
            state.transparent_header_bg = transparent_header_bg;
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
        let current_resets = self.runtime.text.atlas.resets();
        let mut force_full = false;

        if current_resets != self.last_atlas_resets {
            self.last_atlas_resets = current_resets;
            self.max_seen_atlas_row = 0;
            // Clear all other cached windows so none retain stale glyph UVs from the wiped atlas.
            self.cache.clear();
            force_full = true;
        }

        let atlas = &mut self.runtime.text.atlas;
        let atlas_height = current_atlas_height(atlas);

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

fn effective_chrome_metrics(state: &SsdViewState) -> SsdMetrics {
    if state.draw_border {
        state.metrics
    } else {
        state.metrics.without_border()
    }
}

fn chrome_root_container(state: &SsdViewState, metrics: &SsdMetrics, header_block: El) -> El {
    let mut root = col()
        .w(state.width)
        .h(state.height)
        .radius(metrics.outer_radius)
        .clip_rounded(metrics.outer_radius)
        .fill(Color::TRANSPARENT);
    if state.draw_border {
        let bw = metrics.border_width(state.state);
        let border_color = border_color_for_state(state.state, &state.look);
        root = root.padding(bw).border(bw, border_color);
    }
    root.child(header_block).child(spacer())
}

fn build_floating_titlebar_view(state: &SsdViewState) -> El {
    let look = &state.look;
    let metrics = effective_chrome_metrics(state);
    let bw = metrics.border_width(state.state);
    let layout = compute_titlebar_layout(state.width, state.state, &metrics);

    let header_bg = if state.transparent_header_bg {
        Color::TRANSPARENT
    } else if state.state.is_active() {
        look.bg_bar
    } else {
        look.bg_raised
    };
    let caption = TitleCaption::new(state);
    let header_row_h = (metrics.titlebar_height - 1.0).max(1.0);
    let eff_pad_x = (layout.title_rect.x - bw).max(0.0);
    let left_bound = layout.title_rect.x;
    let first_btn_x = layout
        .float_button
        .or(layout.maximize_button)
        .or(layout.close_button)
        .map(|r| r.x);

    let mut header_row = row().w_full().h(header_row_h).px(eff_pad_x).items_center();

    let title_w = layout.title_rect.width;
    if title_w > 0.0 {
        header_row = header_row.child(caption.build(state, title_w, header_row_h));
    }
    if let Some(btn_x) = first_btn_x {
        let title_end = if title_w > 0.0 {
            left_bound + title_w
        } else {
            left_bound
        };
        let gap = (btn_x - title_end).max(0.0);
        if gap > 0.0 {
            header_row = header_row.child(el().w(gap).h(1.0));
        }
    }

    if let Some(buttons) = titlebar_buttons(state, &layout) {
        header_row = header_row.child(buttons);
    }

    let header_block = col()
        .w_full()
        .h(metrics.titlebar_height)
        .fill(header_bg)
        .child(header_row)
        .child(el().w_full().h(1.0).fill(look.border_subtle));

    chrome_root_container(state, &metrics, header_block)
}

struct TitleCaption<'a> {
    title_color: Color,
    accent_dot_color: Color,
    display_title: &'a str,
    app_icon: IconName,
    title_font: TextStyle,
}

impl<'a> TitleCaption<'a> {
    fn new(state: &'a SsdViewState) -> Self {
        let look = &state.look;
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
        let app_icon = resolve_app_icon("", &state.app_id, display_title, false, false, false).name;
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

        Self {
            title_color,
            accent_dot_color,
            display_title,
            app_icon,
            title_font,
        }
    }

    fn build(self, state: &SsdViewState, title_w: f32, header_row_h: f32) -> El {
        let look = &state.look;
        let Self {
            title_color,
            accent_dot_color,
            display_title,
            app_icon,
            title_font,
        } = self;
        let mut title_row = row()
            .w(title_w)
            .h(header_row_h)
            .min_w(0.0)
            .gap(6.0)
            .items_center()
            .clip_rounded(0.0);

        if title_w >= 10.0 {
            title_row = title_row.child(el().size(6.0, 6.0).radius(3.0).fill(accent_dot_color));
        }
        if title_w >= 28.0 {
            title_row = title_row.child(icon_el(
                app_icon,
                13.0,
                if state.state.is_active() {
                    look.text_accent
                } else {
                    look.text_muted
                },
            ));
        }
        if title_w >= 16.0 {
            title_row = title_row.child(
                text(display_title)
                    .font(title_font)
                    .color(title_color)
                    .truncate(),
            );
        }
        title_row
    }
}

impl SsdViewState {
    fn float_icon(&self) -> IconName {
        if self.is_floating {
            IconName::Pin
        } else {
            IconName::LayoutFloating
        }
    }

    fn maximize_icon(&self) -> IconName {
        if self.is_maximized {
            IconName::Restore
        } else {
            IconName::Maximize
        }
    }
}

fn titlebar_buttons(state: &SsdViewState, layout: &TitlebarLayout) -> Option<El> {
    let mut buttons = row().gap(state.metrics.button_gap).items_center();
    let mut has_buttons = false;
    if let Some(rect) = layout.float_button {
        has_buttons = true;
        buttons = buttons.child(build_titlebar_button(
            state,
            rect.width,
            state.float_icon(),
            SsdHitZone::ButtonFloat,
        ));
    }
    if let Some(rect) = layout.maximize_button {
        has_buttons = true;
        buttons = buttons.child(build_titlebar_button(
            state,
            rect.width,
            state.maximize_icon(),
            SsdHitZone::ButtonMaximize,
        ));
    }
    if let Some(rect) = layout.close_button {
        has_buttons = true;
        buttons = buttons.child(build_titlebar_button(
            state,
            rect.width,
            IconName::Close,
            SsdHitZone::ButtonClose,
        ));
    }
    has_buttons.then_some(buttons)
}

fn control_icon_size(button_size: f32) -> f32 {
    (button_size * 0.5).clamp(10.0, DEFAULT_CONTROL_ICON_PX)
}

fn button_rest_fill(look: &KylverLook) -> Color {
    look.kit
        .alpha(look.text_strong, if look.kit.dark { 0.07 } else { 0.05 })
}

fn inactive_tab_fill(look: &KylverLook) -> Color {
    look.kit
        .alpha(look.text_strong, if look.kit.dark { 0.05 } else { 0.04 })
}

fn build_titlebar_button(
    state: &SsdViewState,
    size: f32,
    icon_name: IconName,
    zone: SsdHitZone,
) -> El {
    let look = &state.look;
    let hovered = state.hovered_zone == Some(zone);
    let danger = zone == SsdHitZone::ButtonClose;
    let (bg, icon_color) = if hovered {
        if danger {
            (look.kit.c.danger.bg, look.kit.c.danger.icon)
        } else {
            (look.kit.c.hover, look.text_strong)
        }
    } else {
        let icon = if state.state.is_active() {
            look.text_strong
        } else {
            look.text_base
        };
        (button_rest_fill(look), icon)
    };

    el().size(size, size)
        .center()
        .radius(state.metrics.button_radius)
        .fill(bg)
        .child(icon_el(icon_name, control_icon_size(size), icon_color))
}

fn build_tab_strip_view(state: &SsdViewState) -> El {
    let look = &state.look;
    let metrics = effective_chrome_metrics(state);

    let has_explicit_tabs = !state.tabs.is_empty();
    let fallback_tab;
    let tabs: &[SsdTabItem] = if has_explicit_tabs {
        &state.tabs
    } else {
        fallback_tab = [SsdTabItem {
            window_id: WindowId(0),
            title: resolve_window_title(&state.title, &state.app_id).to_owned(),
            app_id: state.app_id.clone(),
            active: true,
            focused: state.state.is_active(),
        }];
        &fallback_tab
    };

    let slots = compute_tab_strip_layout(state.width, state.state, tabs.len(), &metrics);
    let effective_gap = if slots.len() >= 2 {
        (slots[1].rect.x - (slots[0].rect.x + slots[0].rect.width)).max(0.0)
    } else {
        0.0
    };
    let fonts = TabFonts::new(look);
    let mut tabs_row = row()
        .w_full()
        .h((metrics.tab_strip_height - 1.0).max(1.0))
        .px(metrics.header_padding_x)
        .gap(effective_gap)
        .items_center();

    for (tab, slot) in tabs.iter().zip(slots.iter()) {
        if slot.rect.width <= 0.0 {
            continue;
        }

        tabs_row = tabs_row.child(build_tab_pill(state, tab, slot, &fonts));
    }

    let strip_bg = if state.transparent_header_bg {
        Color::TRANSPARENT
    } else {
        look.bg_bar
    };
    let strip_block = col()
        .w_full()
        .h(metrics.tab_strip_height)
        .fill(strip_bg)
        .child(tabs_row)
        .child(el().w_full().h(1.0).fill(look.border_subtle));

    chrome_root_container(state, &metrics, strip_block)
}

const TAB_CONTENT_GAP_PX: f32 = 4.0;
const TAB_ICON_PX: f32 = 14.0;
const TAB_LABEL_GAP_PX: f32 = 6.0;
const TAB_ICON_MIN_WIDTH_PX: f32 = 28.0;
const TAB_TEXT_MIN_WIDTH_PX: f32 = 16.0;

struct TabContentLayout {
    pad_l: f32,
    pad_r: f32,
    available_label_w: f32,
}

impl TabContentLayout {
    fn for_slot(slot: &TabSlotLayout, has_explicit_tabs: bool) -> Self {
        let close_w = if has_explicit_tabs {
            slot.close_button.map_or(0.0, |rect| rect.width)
        } else {
            0.0
        };
        let pad_l = if slot.rect.width >= 32.0 {
            8.0
        } else {
            (slot.rect.width * 0.25).min(2.0)
        };
        let pad_r = if close_w > 0.0 {
            DEFAULT_TAB_CLOSE_PAD_PX
        } else {
            pad_l
        };
        let close_reserve = if close_w > 0.0 {
            TAB_CONTENT_GAP_PX + close_w
        } else {
            0.0
        };
        let available_label_w = (slot.rect.width - pad_l - pad_r - close_reserve).max(0.0);
        Self {
            pad_l,
            pad_r,
            available_label_w,
        }
    }
}

struct TabFonts {
    active: TextStyle,
    inactive: TextStyle,
}

impl TabFonts {
    fn new(look: &KylverLook) -> Self {
        let font = |weight| {
            scale_text_style(
                TextStyle {
                    size: 12.0,
                    weight,
                    ..look.kit.ty.ui
                }
                .lh(16.0),
                look.font_scale(),
            )
        };
        Self {
            active: font(600.0),
            inactive: font(400.0),
        }
    }
    fn for_tab(&self, tab: &SsdTabItem) -> TextStyle {
        if tab.active {
            self.active
        } else {
            self.inactive
        }
    }

    fn label_group(&self, look: &KylverLook, tab: &SsdTabItem, style: TabLabelStyle) -> El {
        let tab_label = resolve_window_title(&tab.title, &tab.app_id);
        let tab_icon = resolve_app_icon("", &tab.app_id, tab_label, false, false, false);

        let mut label_group = row()
            .grow(1.0)
            .min_w(0.0)
            .gap(TAB_LABEL_GAP_PX)
            .items_center();
        let show_icon = style.width >= TAB_ICON_MIN_WIDTH_PX;
        if show_icon {
            label_group = label_group.child(icon_el(
                tab_icon.name,
                TAB_ICON_PX,
                if tab.active {
                    look.text_strong
                } else {
                    look.text_base
                },
            ));
        }
        let text_w = if show_icon {
            style.width - TAB_ICON_PX - TAB_LABEL_GAP_PX
        } else {
            style.width
        };
        if text_w >= TAB_TEXT_MIN_WIDTH_PX {
            label_group = label_group.child(
                text(tab_label)
                    .font(self.for_tab(tab))
                    .color(style.color)
                    .truncate(),
            );
        }

        label_group
    }
}

fn build_tab_pill(
    state: &SsdViewState,
    tab: &SsdTabItem,
    slot: &TabSlotLayout,
    fonts: &TabFonts,
) -> El {
    let look = &state.look;
    let metrics = &state.metrics;
    let has_explicit_tabs = !state.tabs.is_empty();
    let hovered_tab =
        has_explicit_tabs && state.hovered_zone == Some(SsdHitZone::TabSelect(slot.index));
    let hovered_close =
        has_explicit_tabs && state.hovered_zone == Some(SsdHitZone::TabClose(slot.index));

    let (pill_bg, label_color) = if tab.active || hovered_tab {
        (look.kit.c.hover, look.text_strong)
    } else {
        (inactive_tab_fill(look), look.text_base)
    };
    let indicator_color = tab_indicator(state, tab);
    let content_layout = TabContentLayout::for_slot(slot, has_explicit_tabs);
    let label_group = fonts.label_group(
        look,
        tab,
        TabLabelStyle {
            width: content_layout.available_label_w,
            color: label_color,
        },
    );
    let pill_content = tab_content(state, slot, label_group, hovered_close);
    let mut pill = col()
        .w(slot.rect.width)
        .h(slot.rect.height)
        .radius(metrics.button_radius)
        .clip_rounded(metrics.button_radius)
        .fill(pill_bg)
        .child(pill_content)
        .child(
            el().w_full()
                .h(DEFAULT_TAB_INDICATOR_PX)
                .fill(indicator_color),
        );

    if tab.active {
        pill = pill.border(1.0, look.kit.alpha(look.accent, 0.42));
    }

    pill
}

fn tab_content(
    state: &SsdViewState,
    slot: &TabSlotLayout,
    label_group: El,
    hovered_close: bool,
) -> El {
    let look = &state.look;
    let metrics = &state.metrics;
    let content_layout = TabContentLayout::for_slot(slot, !state.tabs.is_empty());
    let mut pill_content = row()
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .pl(content_layout.pad_l)
        .pr(content_layout.pad_r)
        .gap(TAB_CONTENT_GAP_PX)
        .items_center()
        .child(label_group);

    // Only render tab close buttons for explicit tabs, matching `hit_test_window_local` which
    // maps empty-tab strips exclusively to `TitlebarDrag`.
    if !state.tabs.is_empty()
        && let Some(close_rect) = slot.close_button
    {
        let (close_bg, close_fg) = if hovered_close {
            (look.kit.alpha(look.text_strong, 0.14), look.text_strong)
        } else {
            (Color::TRANSPARENT, look.text_base)
        };
        let icon_sz = control_icon_size(close_rect.width.min(close_rect.height));
        pill_content = pill_content.child(
            el().size(close_rect.width, close_rect.height)
                .center()
                .radius(metrics.button_radius)
                .fill(close_bg)
                .child(icon_el(IconName::Close, icon_sz, close_fg)),
        );
    }

    pill_content
}

fn tab_indicator(state: &SsdViewState, tab: &SsdTabItem) -> Color {
    if !tab.active {
        return Color::TRANSPARENT;
    }
    if tab.focused || state.state.is_active() {
        state.look.accent
    } else {
        state.look.border_base
    }
}

struct TabLabelStyle {
    width: f32,
    color: Color,
}

fn resolve_window_title<'a>(title: &'a str, app_id: &'a str) -> &'a str {
    let trimmed_title = title.trim();
    if !trimmed_title.is_empty() {
        return trimmed_title;
    }
    let readable_app = readable_app_name(app_id);
    if !readable_app.is_empty() {
        return readable_app;
    }
    "Window"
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
                ..WindowPose::default()
            },
            tabs: Vec::new(),
            hovered_zone: None,
        }
    }

    fn assert_cache_counts(builder: &SsdSceneBuilder, misses: u64, hits: u64) {
        assert_eq!(builder.cache_misses(), misses);
        assert_eq!(builder.cache_hits(), hits);
    }

    fn assert_empty_cache(builder: &SsdSceneBuilder) {
        assert_eq!(builder.cached_window_count(), 0);
        assert_eq!(builder.cache_hits(), 0);
        assert_eq!(builder.cache_misses(), 0);
    }

    #[test]
    fn builder_enforces_cpu_only_font_smoothing_off() {
        let builder = SsdSceneBuilder::new();
        assert_eq!(builder.font_smoothing(), FontSmoothing::Off);
        assert_eq!(builder.scale(), 1.0);
        assert_empty_cache(&builder);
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

        let dirty = assert_floating_output(&mut builder, &tokens);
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

    fn assert_floating_output(
        builder: &mut SsdSceneBuilder,
        tokens: &SemanticTokens,
    ) -> (u32, u32) {
        // FloatingTitlebar emits rich instances (frame, header, title glyphs, Lucide icons)
        // and populates the shared R8 glyph/icon atlas.
        let float_spec = floating_spec(20, "Kylver Editor");
        let output = builder.build_frame_output(&float_spec, tokens, 1);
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
        dirty
    }

    #[test]
    fn caches_unchanged_windows_and_ignores_pose_translation_rotation_scale() {
        let mut builder = SsdSceneBuilder::new();
        let tokens = SemanticTokens::dark_default();
        let mut spec = floating_spec(42, "Idle Terminal");

        let first_len = builder.sync_window(&spec, &tokens, 1).len();
        assert!(first_len > 0);
        assert_cache_counts(&builder, 1, 0);
        let _ = builder.take_atlas_dirty();

        // Identical spec hits cache with zero Rune relayout or atlas writes.
        let second_len = builder.sync_window(&spec, &tokens, 1).len();
        assert_eq!(second_len, first_len);
        assert_cache_counts(&builder, 1, 1);
        assert_eq!(builder.take_atlas_dirty(), None);

        // Moving position, rotating, or scaling WindowPose keeps window-local SSD cached.
        spec.pose.rect.x = 320.0;
        spec.pose.rect.y = 240.0;
        spec.pose.rotation = 0.25;
        spec.pose.scale = 1.25;
        let moved_len = builder.sync_window(&spec, &tokens, 1).len();
        assert_eq!(moved_len, first_len);
        assert_cache_counts(&builder, 1, 2);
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

        // Hover zone change triggers rebuild (e.g. close button danger hover emits a borderless
        // danger fill without altering geometry).
        let unhovered = builder
            .cached_instances(WindowId(50))
            .expect("cached before hover")
            .to_vec();
        spec.hovered_zone = Some(SsdHitZone::ButtonClose);
        let hovered = builder.sync_window(&spec, &tokens, 1).to_vec();
        assert_eq!(builder.cache_misses(), 3);
        let metrics = SsdMetrics::from_tokens(&tokens);
        let close_rect = compute_titlebar_layout(spec.pose.rect.width, spec.state, &metrics)
            .close_button
            .expect("close button fits");
        let look = KylverLook::from_tokens_with_focus(&tokens, spec.state.is_active());
        let expected_fill = look.kit.c.danger.bg.premul_srgb(1.0);
        let hovered_btn = hovered
            .iter()
            .find(|inst| {
                matches_button(inst, close_rect, 1.0)
                    && (inst.fill[0] - expected_fill[0]).abs() < 1e-3
                    && (inst.fill[1] - expected_fill[1]).abs() < 1e-3
                    && (inst.fill[2] - expected_fill[2]).abs() < 1e-3
            })
            .expect("hovering close button should emit borderless danger hover fill");
        assert_eq!(
            hovered_btn.params[0], 0.0,
            "hovered close button must not draw a border"
        );
        assert_ne!(
            hovered.iter().map(|i| i.fill).collect::<Vec<_>>(),
            unhovered.iter().map(|i| i.fill).collect::<Vec<_>>(),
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

    struct FrameBounds {
        rect: Rect,
        border: f32,
    }

    impl FrameBounds {
        fn new(spec: &SsdWindowSpec, metrics: &SsdMetrics) -> Self {
            Self {
                rect: spec.pose.rect,
                border: metrics.border_width(spec.state),
            }
        }

        fn is_outer_border(&self, inst: &Instance) -> bool {
            let [x, y, w, h] = inst.rect;
            x < self.border - 0.5
                || x + w > self.rect.width - self.border + 0.5
                || y < self.border - 0.5
                || y + h > self.rect.height - self.border + 0.5
        }

        fn is_visible_chrome(&self, inst: &Instance) -> bool {
            let [_, _, w, h] = inst.rect;
            assert!(inst.rect.into_iter().all(f32::is_finite));
            !self.is_outer_border(inst) && w > 0.0 && h > 0.0
        }

        fn assert_clip(&self, inst: &Instance) {
            // Outer clip_rounded constrains descendants to the frame rect.
            assert!(inst.clip[0] >= -0.5 && inst.clip[2] <= self.rect.width + 0.5);
            assert!(inst.clip[1] >= -0.5 && inst.clip[3] <= self.rect.height + 0.5);
        }
    }

    fn matches_button(inst: &Instance, expected: Rect, position_tolerance: f32) -> bool {
        let [x, y, w, h] = inst.rect;
        (x - expected.x).abs() <= position_tolerance
            && (y - expected.y).abs() <= position_tolerance
            && (w - expected.width).abs() <= 1.0
            && (h - expected.height).abs() <= 1.0
    }

    #[test]
    fn emitted_instances_align_with_ssd_insets_and_titlebar_layout_including_narrow_windows() {
        let mut builder = SsdSceneBuilder::new();
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);

        for (win_id, width) in [(101u64, 480.0_f32), (102, 48.0), (103, 42.0), (104, 30.0)] {
            let mut spec = floating_spec(win_id, "Long Window Title That Should Clip Cleanly");
            spec.pose.rect = Rect::new(0.0, 0.0, width, 200.0);
            let insets = metrics.insets(spec.style, spec.state);
            let frame = FrameBounds::new(&spec, &metrics);
            let bw = frame.border;
            let layout = compute_titlebar_layout(width, spec.state, &metrics);

            // Inspect unhovered instances: non-border chrome stays strictly above `insets.top`.
            let instances = builder.sync_window(&spec, &tokens, 1);
            assert!(!instances.is_empty());
            for inst in instances {
                if frame.is_visible_chrome(inst) {
                    let [x, y, w, h] = inst.rect;
                    assert!(
                        y + h <= insets.top + 0.5,
                        "chrome instance rect {:?} overlapped content area (insets.top={}) at width={width}",
                        inst.rect,
                        insets.top
                    );
                    assert!(
                        x >= bw - 0.5 && x + w <= width - bw + 0.5,
                        "chrome instance rect {:?} overflowed horizontal frame at width={width}",
                        inst.rect
                    );
                    frame.assert_clip(inst);
                }
            }

            // Hovering each visible button must emit a background rect matching TitlebarLayout.
            for (zone, expected_rect) in [
                (SsdHitZone::ButtonClose, layout.close_button),
                (SsdHitZone::ButtonMaximize, layout.maximize_button),
                (SsdHitZone::ButtonFloat, layout.float_button),
            ] {
                let Some(expected) = expected_rect else {
                    continue;
                };
                spec.hovered_zone = Some(zone);
                let hovered_instances = builder.sync_window(&spec, &tokens, 1);
                let matched = hovered_instances
                    .iter()
                    .any(|inst| matches_button(inst, expected, 1.0));
                assert!(
                    matched,
                    "expected hovered {zone:?} instance matching {expected:?} at width={width}; emitted rects: {:?}",
                    hovered_instances.iter().map(|i| i.rect).collect::<Vec<_>>()
                );
            }
        }
    }

    fn tab_strip_spec(win_id: u64, width: f32, tab_count: usize) -> SsdWindowSpec {
        let mut spec = floating_spec(win_id, "Tabbed Container");
        spec.style = DecorationStyle::TabStrip;
        spec.is_floating = false;
        spec.pose.rect = Rect::new(0.0, 0.0, width, 200.0);
        spec.tabs = (0..tab_count)
            .map(|i| SsdTabItem {
                window_id: WindowId(1000 + i as u64),
                title: format!("Tab {i}"),
                app_id: "foot".to_owned(),
                active: i == 0,
                focused: i == 0,
            })
            .collect();

        spec
    }

    #[test]
    fn emitted_tab_strip_instances_align_with_layout_and_suppress_empty_tab_close() {
        let mut builder = SsdSceneBuilder::new();
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);

        // Standard 3-tab strip + crowded 20-tab strip + extreme narrow 12px strip.
        for (win_id, width, tab_count) in [
            (201u64, 500.0_f32, 3usize),
            (202, 100.0, 20),
            (203, 12.0, 3),
        ] {
            let mut spec = tab_strip_spec(win_id, width, tab_count);
            let insets = metrics.insets(spec.style, spec.state);
            let frame = FrameBounds::new(&spec, &metrics);
            let bw = frame.border;
            let instances = builder.sync_window(&spec, &tokens, 1);
            assert!(!instances.is_empty());

            for inst in instances {
                if frame.is_visible_chrome(inst) {
                    let [x, y, w, h] = inst.rect;
                    assert!(
                        y + h <= insets.top + 0.5,
                        "tab-strip chrome {:?} overlapped content (insets.top={}) at width={width}",
                        inst.rect,
                        insets.top
                    );
                    assert!(
                        x >= bw - 0.5 && x + w <= width - bw + 0.5,
                        "tab-strip chrome {:?} overflowed horizontal bounds at width={width}",
                        inst.rect
                    );
                }
            }

            // On the 3-tab wide strip, hovering TabClose(1) emits a highlight aligned with
            // `compute_tab_strip_layout()[1].close_button`.
            if tab_count == 3 && width >= 400.0 {
                let slots = compute_tab_strip_layout(width, spec.state, spec.tabs.len(), &metrics);
                let expected_close = slots[1]
                    .close_button
                    .expect("wide tab must include close button");
                spec.hovered_zone = Some(SsdHitZone::TabClose(1));
                let hovered_instances = builder.sync_window(&spec, &tokens, 1);
                let matched = hovered_instances
                    .iter()
                    .any(|inst| matches_button(inst, expected_close, 1.5));
                assert!(
                    matched,
                    "expected hovered TabClose(1) matching {expected_close:?}; emitted rects: {:?}",
                    hovered_instances.iter().map(|i| i.rect).collect::<Vec<_>>()
                );
            }
        }

        // Empty-tab fallback suppresses the dead close button (hovering TabClose(0) has no effect).
        let mut empty_tabs = floating_spec(204, "Lone Fallback");
        empty_tabs.style = DecorationStyle::TabStrip;
        empty_tabs.is_floating = false;
        empty_tabs.tabs.clear();
        empty_tabs.hovered_zone = None;
        let base_count = builder.sync_window(&empty_tabs, &tokens, 1).len();

        empty_tabs.hovered_zone = Some(SsdHitZone::TabClose(0));
        let hover_close_count = builder.sync_window(&empty_tabs, &tokens, 1).len();
        assert_eq!(
            hover_close_count, base_count,
            "empty-tab fallback must not render a close button"
        );
    }

    #[test]
    fn tab_field_mutations_and_atlas_reset_invalidate_cached_windows() {
        let mut builder = SsdSceneBuilder::new();
        let tokens = SemanticTokens::dark_default();

        let mut tabbed = floating_spec(300, "Tabs");
        tabbed.style = DecorationStyle::TabStrip;
        tabbed.tabs = vec![SsdTabItem {
            window_id: WindowId(1),
            title: "One".to_owned(),
            app_id: "foot".to_owned(),
            active: true,
            focused: true,
        }];

        let _ = builder.sync_window(&tabbed, &tokens, 1);
        let mut expected_misses = 1;
        assert_eq!(builder.cache_misses(), expected_misses);

        // Repeated identical spec hits cache with zero relayout.
        let _ = builder.sync_window(&tabbed, &tokens, 1);
        assert_eq!(builder.cache_misses(), expected_misses);
        assert_eq!(builder.cache_hits(), 1);

        // Mutating each SsdTabItem field invalidates the exact Vec<SsdTabItem> cache key.
        tabbed.tabs[0].window_id = WindowId(99);
        let _ = builder.sync_window(&tabbed, &tokens, 1);
        expected_misses += 1;
        assert_eq!(builder.cache_misses(), expected_misses);

        tabbed.tabs[0].app_id = "firefox".to_owned();
        let _ = builder.sync_window(&tabbed, &tokens, 1);
        expected_misses += 1;
        assert_eq!(builder.cache_misses(), expected_misses);

        tabbed.tabs[0].active = false;
        let _ = builder.sync_window(&tabbed, &tokens, 1);
        expected_misses += 1;
        assert_eq!(builder.cache_misses(), expected_misses);

        tabbed.tabs[0].focused = false;
        let _ = builder.sync_window(&tabbed, &tokens, 1);
        expected_misses += 1;
        assert_eq!(builder.cache_misses(), expected_misses);

        tabbed.tabs.push(SsdTabItem {
            window_id: WindowId(2),
            title: "Two".to_owned(),
            app_id: "nvim".to_owned(),
            active: true,
            focused: true,
        });
        let _ = builder.sync_window(&tabbed, &tokens, 1);
        expected_misses += 1;
        assert_eq!(builder.cache_misses(), expected_misses);

        // Populate a second window and simulate an atlas reset transition.
        let other = floating_spec(301, "Other Window");
        let _ = builder.sync_window(&other, &tokens, 1);
        expected_misses += 1;
        assert_eq!(builder.cached_window_count(), 2);

        // Simulate atlas reset detected on next sync_window: evicts ALL stale cached windows.
        builder.last_atlas_resets = builder.atlas().resets().wrapping_add(1);
        let _ = builder.sync_window(&other, &tokens, 1);
        expected_misses += 1;
        assert_eq!(builder.cache_misses(), expected_misses);
        assert!(
            builder.cached_instances(WindowId(300)).is_none(),
            "atlas reset must evict other windows holding stale glyph UVs"
        );
        assert_eq!(builder.cached_window_count(), 1);

        // Also verify mid-render reset detection inside `sync_atlas_dirty_bounds` clears cache.
        let _ = builder.sync_window(&tabbed, &tokens, 1);
        assert_eq!(builder.cached_window_count(), 2);
        builder.last_atlas_resets = builder.atlas().resets().wrapping_add(1);
        builder.sync_atlas_dirty_bounds();
        assert_eq!(builder.cached_window_count(), 0);
    }

    #[test]
    fn sync_window_with_revision_is_monotonic_on_rebuild_and_stable_on_cache_hit() {
        let tokens = SemanticTokens::dark_default();
        let mut builder = SsdSceneBuilder::new();
        let mut spec = floating_spec(400, "Initial");
        assert_eq!(builder.window_revision(WindowId(400)), None);

        let (inst1, rev1) = builder.sync_window_with_revision(&spec, &tokens, 1);
        assert!(!inst1.is_empty());
        assert_eq!(rev1, 1);
        assert_eq!(builder.window_revision(WindowId(400)), Some(1));

        // Steady-state cache hit preserves revision.
        let (_, rev2) = builder.sync_window_with_revision(&spec, &tokens, 1);
        assert_eq!(rev2, rev1);
        assert_eq!(builder.cache_hits(), 1);

        // Title change triggers rebuild and advances revision.
        spec.title = "Updated".to_owned();
        let (_, rev3) = builder.sync_window_with_revision(&spec, &tokens, 1);
        assert!(rev3 > rev1);
        assert_eq!(builder.window_revision(WindowId(400)), Some(rev3));

        // Scale change clears cache and rebuilds with a strictly higher revision.
        builder.set_scale(2.0);
        assert_eq!(builder.window_revision(WindowId(400)), None);
        let (_, rev4) = builder.sync_window_with_revision(&spec, &tokens, 1);
        assert!(rev4 > rev3);
        assert_eq!(builder.window_revision(WindowId(400)), Some(rev4));

        // Removing and re-inserting the same WindowId advances revision monotonically.
        builder.remove_window(WindowId(400));
        assert_eq!(builder.window_revision(WindowId(400)), None);
        let (_, rev5) = builder.sync_window_with_revision(&spec, &tokens, 1);
        assert!(rev5 > rev4);
        assert_eq!(builder.window_revision(WindowId(400)), Some(rev5));

        // Invalidating all cached windows and rebuilding advances revision monotonically.
        builder.invalidate_all();
        assert_eq!(builder.window_revision(WindowId(400)), None);
        let (_, rev6) = builder.sync_window_with_revision(&spec, &tokens, 1);
        assert!(rev6 > rev5);
        assert_eq!(builder.window_revision(WindowId(400)), Some(rev6));
    }

    fn sample_chrome_view(
        id: u64,
        app_id: &str,
        title: &str,
        tokens: &SemanticTokens,
    ) -> SsdViewState {
        let mut spec = floating_spec(id, title);
        spec.app_id = app_id.to_owned();
        SsdViewState {
            title: spec.title,
            app_id: spec.app_id,
            style: spec.style,
            state: spec.state,
            is_floating: spec.is_floating,
            is_maximized: spec.is_maximized,
            draw_border: true,
            transparent_header_bg: false,
            width: 480.0,
            height: 320.0,
            tabs: vec![SsdTabItem {
                window_id: spec.window_id,
                title: title.to_owned(),
                app_id: app_id.to_owned(),
                active: true,
                focused: true,
            }],
            hovered_zone: None,
            look: KylverLook::from_tokens(tokens),
            metrics: SsdMetrics::from_tokens(tokens),
        }
    }

    #[test]
    fn floating_and_tabbed_chrome_resolve_consistent_icons_and_readable_titles() {
        let tokens = SemanticTokens::dark_default();
        let cases = [
            (
                "dev.zed.Zed",
                "kylver-de — README.md",
                "kylver-de — README.md",
                IconName::Code,
            ),
            ("dev.zed.Zed", "", "Zed", IconName::Code),
            (
                "foot",
                "agy ~/d/kylver-de",
                "agy ~/d/kylver-de",
                IconName::Terminal,
            ),
            (
                "foot",
                "Kylver Settings",
                "Kylver Settings",
                IconName::Terminal,
            ),
            (
                "org.kylver.Settings",
                "Kylver Settings",
                "Kylver Settings",
                IconName::KylverLogo,
            ),
            ("org.kylver.Settings", "", "Settings", IconName::KylverLogo),
            ("ai.opencode.desktop.dev", "", "opencode", IconName::Code),
        ];

        for (idx, (app_id, title, expected_title, expected_icon)) in cases.into_iter().enumerate() {
            assert_eq!(resolve_window_title(title, app_id), expected_title);
            let view = sample_chrome_view(500 + idx as u64, app_id, title, &tokens);
            let caption = TitleCaption::new(&view);
            assert_eq!(caption.display_title, expected_title);
            assert_eq!(caption.app_icon, expected_icon);
            let tab_icon = resolve_app_icon(
                "",
                &view.tabs[0].app_id,
                expected_title,
                false,
                false,
                false,
            );
            assert_eq!(tab_icon.name, expected_icon);
        }
    }

    fn theme_pair() -> [SemanticTokens; 2] {
        let light = kylver_tokens::presets::preset_by_name("kylver-light").expect("kylver-light");
        [SemanticTokens::dark_default(), light]
    }

    fn color_close(a: [f32; 4], b: [f32; 4]) -> bool {
        (0..4).all(|i| (a[i] - b[i]).abs() < 1e-3)
    }

    fn assert_close_hover_radii(radii: [f32; 4], square: bool, label: &str) {
        if square {
            assert!(
                radii.iter().all(|&r| r == 0.0),
                "{label} must use exact r = 0.0 in square mode, got {radii:?}"
            );
        } else {
            assert!(
                radii.iter().all(|&r| r > 0.0),
                "{label} must use rounded corners in rounded mode, got {radii:?}"
            );
        }
    }

    #[test]
    fn close_hover_is_borderless_and_preserves_active_tab_underline() {
        assert_eq!(control_icon_size(32.0), DEFAULT_CONTROL_ICON_PX);
        let mut builder = SsdSceneBuilder::new();
        for (t_idx, base_tokens) in theme_pair().into_iter().enumerate() {
            for (r_idx, percent) in [0u16, 100u16].into_iter().enumerate() {
                let mut tokens = base_tokens.clone();
                tokens.roundness = SemanticTokens::roundness_from_percent(percent);
                let square = percent == 0;
                let rev = (t_idx * 10 + r_idx + 1) as u64;
                let metrics = SsdMetrics::from_tokens(&tokens);
                let look = KylverLook::from_tokens_with_focus(&tokens, true);

                let mut fspec = floating_spec(700 + rev, "Fjord.png");
                fspec.pose.rect = Rect::new(0.0, 0.0, 520.0, 200.0);
                fspec.hovered_zone = Some(SsdHitZone::ButtonClose);
                let close_rect = compute_titlebar_layout(520.0, fspec.state, &metrics)
                    .close_button
                    .expect("close");
                let f_inst = builder.sync_window(&fspec, &tokens, rev);
                let f_close_fill = look.kit.c.danger.bg.premul_srgb(1.0);
                let f_btn = f_inst
                    .iter()
                    .find(|i| {
                        matches_button(i, close_rect, 1.0) && color_close(i.fill, f_close_fill)
                    })
                    .expect("window close hover fill");
                assert_eq!(f_btn.params[0], 0.0);
                assert_eq!(f_btn.border, [0.0; 4]);
                assert_close_hover_radii(f_btn.radii, square, "window close");

                let mut tspec = tab_strip_spec(800 + rev, 520.0, 3);
                tspec.hovered_zone = Some(SsdHitZone::TabClose(0));
                let slot0 = compute_tab_strip_layout(520.0, tspec.state, 3, &metrics)[0];
                let tc_rect = slot0.close_button.expect("tab 0 close");
                let t_inst = builder.sync_window(&tspec, &tokens, rev);
                let tc_fill = look.kit.alpha(look.text_strong, 0.14).premul_srgb(1.0);
                let tc_btn = t_inst
                    .iter()
                    .find(|i| matches_button(i, tc_rect, 1.0) && color_close(i.fill, tc_fill))
                    .expect("tab close hover fill");
                assert_eq!(tc_btn.params[0], 0.0);
                assert_eq!(tc_btn.border, [0.0; 4]);
                assert_close_hover_radii(tc_btn.radii, square, "tab close");

                let accent_fill = look.accent.premul_srgb(1.0);
                let underline = t_inst
                    .iter()
                    .find(|i| {
                        color_close(i.fill, accent_fill)
                            && (i.rect[2] - slot0.rect.width).abs() <= 1.0
                            && (i.rect[3] - DEFAULT_TAB_INDICATOR_PX).abs() <= 0.5
                    })
                    .expect("active tab bottom underline must remain visible");
                let expected_y = slot0.rect.y + slot0.rect.height - DEFAULT_TAB_INDICATOR_PX;
                assert!((underline.rect[1] - expected_y).abs() <= 0.5);
                assert!(tc_btn.rect[1] + tc_btn.rect[3] <= underline.rect[1] + 0.05);
            }
        }
    }

    #[test]
    fn painted_controls_align_with_layout_at_fractional_scales() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);
        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            let mut builder = SsdSceneBuilder::with_scale(scale);
            let scale_rect =
                |r: Rect| Rect::new(r.x * scale, r.y * scale, r.width * scale, r.height * scale);
            let tol = 1.0_f32;

            let mut fspec = floating_spec(900, "Scaled");
            fspec.pose.rect = Rect::new(0.0, 0.0, 520.0, 200.0);
            let tb = compute_titlebar_layout(520.0, fspec.state, &metrics);
            for (zone, expected) in [
                (SsdHitZone::ButtonClose, tb.close_button.expect("close")),
                (
                    SsdHitZone::ButtonMaximize,
                    tb.maximize_button.expect("maximize"),
                ),
                (SsdHitZone::ButtonFloat, tb.float_button.expect("float")),
            ] {
                fspec.hovered_zone = Some(zone);
                let expected_phys = scale_rect(expected);
                let instances = builder.sync_window(&fspec, &tokens, 1);
                assert!(
                    instances
                        .iter()
                        .any(|i| matches_button(i, expected_phys, tol)),
                    "scale={scale} {zone:?} painted rect drifted from {expected_phys:?}; emitted: {:?}",
                    instances.iter().map(|i| i.rect).collect::<Vec<_>>()
                );
            }

            let mut tspec = tab_strip_spec(901, 520.0, 3);
            let slots = compute_tab_strip_layout(520.0, tspec.state, 3, &metrics);
            for slot in slots {
                let expected_phys = scale_rect(slot.close_button.expect("tab close"));
                tspec.hovered_zone = Some(SsdHitZone::TabClose(slot.index));
                let instances = builder.sync_window(&tspec, &tokens, 1);
                assert!(
                    instances
                        .iter()
                        .any(|i| matches_button(i, expected_phys, tol)),
                    "scale={scale} TabClose({}) painted rect drifted from {expected_phys:?}; emitted: {:?}",
                    slot.index,
                    instances.iter().map(|i| i.rect).collect::<Vec<_>>()
                );
            }
        }
    }

    fn srgb_luminance(c: Color) -> f32 {
        let lin = |ch: f32| {
            let v = ch.clamp(0.0, 1.0);
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }

    fn blend_over(bg: Color, fg: Color) -> Color {
        let a = fg.a.clamp(0.0, 1.0);
        Color {
            r: bg.r * (1.0 - a) + fg.r * a,
            g: bg.g * (1.0 - a) + fg.g * a,
            b: bg.b * (1.0 - a) + fg.b * a,
            a: 1.0,
        }
    }

    fn contrast_ratio(fg: Color, bg: Color) -> f32 {
        let l1 = srgb_luminance(fg);
        let l2 = srgb_luminance(bg);
        (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
    }

    #[test]
    fn dark_and_light_chrome_colors_meet_contrast_thresholds() {
        for tokens in theme_pair() {
            let look = KylverLook::from_tokens_with_focus(&tokens, true);
            let active_bg = blend_over(look.bg_bar, look.kit.c.hover);
            let inactive_bg = blend_over(look.bg_bar, inactive_tab_fill(&look));
            let rest_btn_bg = blend_over(look.bg_bar, button_rest_fill(&look));
            let close_hover_bg = blend_over(look.bg_bar, look.kit.c.danger.bg);
            let tab_close_hover_bg = blend_over(active_bg, look.kit.alpha(look.text_strong, 0.14));

            assert!(contrast_ratio(look.text_strong, active_bg) >= 4.5);
            assert!(contrast_ratio(look.text_base, inactive_bg) >= 4.5);
            assert!(contrast_ratio(look.accent, active_bg) >= 3.0);
            assert!(contrast_ratio(look.text_strong, rest_btn_bg) >= 3.0);
            assert!(contrast_ratio(look.kit.c.danger.icon, close_hover_bg) >= 3.0);
            assert!(contrast_ratio(look.text_strong, tab_close_hover_bg) >= 3.0);
        }
    }

    fn glyph_instances_in_slot(
        instances: &[Instance],
        slot_rect: Rect,
        scale: f32,
    ) -> Vec<&Instance> {
        let sx0 = slot_rect.x * scale;
        let sy0 = slot_rect.y * scale;
        let sx1 = (slot_rect.x + slot_rect.width) * scale;
        let sy1 = (slot_rect.y + slot_rect.height) * scale;
        instances
            .iter()
            .filter(|inst| {
                inst.params[1] != rune::render::KIND_RECT
                    && inst.rect[2] > 0.0
                    && inst.rect[3] > 0.0
                    && inst.rect[0] + inst.rect[2] > sx0 + 0.1
                    && inst.rect[0] < sx1 - 0.1
                    && inst.rect[1] + inst.rect[3] > sy0 + 0.1
                    && inst.rect[1] < sy1 - 0.1
            })
            .collect()
    }

    fn glyph_clip_right(inst: &Instance) -> f32 {
        let raw_right = inst.rect[0] + inst.rect[2];
        if inst.clip[2] < 1e8 {
            raw_right.min(inst.clip[2])
        } else {
            raw_right
        }
    }

    fn assert_slot_labels_clear_of_close(
        instances: &[Instance],
        slot: &TabSlotLayout,
        scale: f32,
        width: f32,
    ) {
        let close = slot.close_button.expect("close button visible");
        let close_left = close.x * scale;
        let content_layout = TabContentLayout::for_slot(slot, true);
        let label_glyphs: Vec<_> = glyph_instances_in_slot(instances, slot.rect, scale)
            .into_iter()
            .filter(|inst| inst.rect[0] < close_left - 0.1)
            .collect();

        if content_layout.available_label_w < TAB_TEXT_MIN_WIDTH_PX {
            assert!(
                label_glyphs.is_empty(),
                "width={width} scale={scale} tab={} avail={} should suppress label/icon glyphs, got {:?}",
                slot.index,
                content_layout.available_label_w,
                label_glyphs.iter().map(|i| i.rect).collect::<Vec<_>>()
            );
            return;
        }

        for inst in label_glyphs {
            let clip_right = glyph_clip_right(inst);
            assert!(
                clip_right <= close_left + 0.5,
                "width={width} scale={scale} tab={} avail={} glyph {:?} (clip {:?}) overlapped TabClose left edge {close_left}",
                slot.index,
                content_layout.available_label_w,
                inst.rect,
                inst.clip
            );
        }
    }

    fn assert_tab_strip_width_clear(width: f32, scale: f32, win_id: u64) {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let mut builder = SsdSceneBuilder::with_scale(scale);
        let spec = tab_strip_spec(win_id, width, 3);
        let slots = compute_tab_strip_layout(width, spec.state, 3, &metrics);
        let instances = builder.sync_window(&spec, &tokens, 1);
        for slot in &slots {
            assert_slot_labels_clear_of_close(instances, slot, scale, width);
        }
    }

    #[test]
    fn narrow_tab_labels_and_icons_never_overlap_close_button() {
        let widths = [184.0_f32, 196.0, 240.0, 256.0, 264.0, 300.0];
        for scale in [1.0_f32, 2.0] {
            for (idx, width) in widths.into_iter().enumerate() {
                assert_tab_strip_width_clear(width, scale, 950 + idx as u64);
            }
        }
    }

    fn has_full_frame_border(instances: &[Instance], rect: Rect) -> bool {
        instances.iter().any(|inst| {
            let [x, y, w, h] = inst.rect;
            inst.params[0] > 0.0
                && x.abs() <= 0.5
                && y.abs() <= 0.5
                && (w - rect.width).abs() <= 0.5
                && (h - rect.height).abs() <= 0.5
        })
    }

    fn has_flush_header_bg(instances: &[Instance], rect: Rect) -> bool {
        instances.iter().any(|inst| {
            let [x, y, w, h] = inst.rect;
            x.abs() <= 0.5
                && y.abs() <= 0.5
                && (w - rect.width).abs() <= 0.5
                && (h - rect.height).abs() <= 0.5
        })
    }

    #[test]
    fn borderless_floating_titlebar_omits_frame_border_and_aligns_flush() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let borderless = metrics.without_border();
        let mut builder = SsdSceneBuilder::new();
        let mut float_spec = floating_spec(1001, "Floating Window");
        float_spec.hovered_zone = Some(SsdHitZone::ButtonClose);
        let frame_rect = float_spec.pose.rect;
        let header_rect = Rect::new(0.0, 0.0, frame_rect.width, metrics.titlebar_height);

        let (no_border_float, rev1) = builder.sync_window_with_options(
            &float_spec,
            &tokens,
            SsdSyncOptions {
                theme_revision: 1,
                draw_border: false,
                transparent_header_bg: false,
            },
        );
        assert!(!no_border_float.is_empty());
        assert!(!has_full_frame_border(no_border_float, frame_rect));
        let expected_close =
            compute_titlebar_layout(frame_rect.width, float_spec.state, &borderless)
                .close_button
                .expect("close button");
        assert!(
            no_border_float
                .iter()
                .any(|inst| matches_button(inst, expected_close, 0.5))
        );
        assert!(has_flush_header_bg(no_border_float, header_rect));

        let (with_border_float, rev2) = builder.sync_window_with_options(
            &float_spec,
            &tokens,
            SsdSyncOptions {
                theme_revision: 1,
                draw_border: true,
                transparent_header_bg: false,
            },
        );
        assert!(rev2 > rev1);
        assert!(has_full_frame_border(with_border_float, frame_rect));
    }

    #[test]
    fn borderless_tab_strip_and_tiling_respect_draw_border() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let borderless = metrics.without_border();
        let mut builder = SsdSceneBuilder::new();
        let no_border = SsdSyncOptions {
            theme_revision: 1,
            draw_border: false,
            transparent_header_bg: false,
        };
        let with_border = SsdSyncOptions {
            theme_revision: 1,
            draw_border: true,
            transparent_header_bg: false,
        };

        let mut tab_spec = tab_strip_spec(1002, 480.0, 2);
        tab_spec.hovered_zone = Some(SsdHitZone::TabClose(1));
        let tab_rect = tab_spec.pose.rect;
        let strip_rect = Rect::new(0.0, 0.0, tab_rect.width, metrics.tab_strip_height);
        let (no_border_tab, _) = builder.sync_window_with_options(&tab_spec, &tokens, no_border);
        assert!(!has_full_frame_border(no_border_tab, tab_rect));
        let expected_tab_close =
            compute_tab_strip_layout(tab_rect.width, tab_spec.state, 2, &borderless)[1]
                .close_button
                .expect("tab close button");
        assert!(
            no_border_tab
                .iter()
                .any(|inst| matches_button(inst, expected_tab_close, 1.0))
        );
        assert!(has_flush_header_bg(no_border_tab, strip_rect));
        let (with_border_tab, _) =
            builder.sync_window_with_options(&tab_spec, &tokens, with_border);
        assert!(has_full_frame_border(with_border_tab, tab_rect));

        let mut tiled_spec = floating_spec(1003, "Tiled");
        tiled_spec.style = DecorationStyle::TilingBorder;
        tiled_spec.is_floating = false;
        let (no_border_tiled, _) =
            builder.sync_window_with_options(&tiled_spec, &tokens, no_border);
        assert!(no_border_tiled.is_empty());
        let (with_border_tiled, _) =
            builder.sync_window_with_options(&tiled_spec, &tokens, with_border);
        assert!(has_full_frame_border(
            with_border_tiled,
            tiled_spec.pose.rect
        ));
    }

    #[test]
    fn transparent_header_bg_omits_solid_header_fill_and_invalidates_revision() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let mut builder = SsdSceneBuilder::new();
        let float_spec = floating_spec(1004, "Brushed Window");
        let header_rect = Rect::new(
            0.0,
            0.0,
            float_spec.pose.rect.width,
            metrics.titlebar_height,
        );

        let (opaque_float, rev1) = builder.sync_window_with_options(
            &float_spec,
            &tokens,
            SsdSyncOptions {
                theme_revision: 1,
                draw_border: false,
                transparent_header_bg: false,
            },
        );
        assert!(has_flush_header_bg(opaque_float, header_rect));

        let (trans_float, rev2) = builder.sync_window_with_options(
            &float_spec,
            &tokens,
            SsdSyncOptions {
                theme_revision: 1,
                draw_border: false,
                transparent_header_bg: true,
            },
        );
        assert!(rev2 > rev1);
        assert!(!trans_float.is_empty());
        assert!(!has_flush_header_bg(trans_float, header_rect));

        let tab_spec = tab_strip_spec(1005, 480.0, 2);
        let strip_rect = Rect::new(0.0, 0.0, tab_spec.pose.rect.width, metrics.tab_strip_height);
        let (trans_tab, _) = builder.sync_window_with_options(
            &tab_spec,
            &tokens,
            SsdSyncOptions {
                theme_revision: 1,
                draw_border: false,
                transparent_header_bg: true,
            },
        );
        assert!(!trans_tab.is_empty());
        assert!(!has_flush_header_bg(trans_tab, strip_rect));
    }
}
