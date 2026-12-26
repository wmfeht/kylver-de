// SPDX-License-Identifier: MIT

//! CPU-side Rune overview window label pill compiler and glyph atlas owner.
//!
//! Compiles an overview window card's caption pill (app icon badge, semibold ellipsized title,
//! muted `app_id` subtitle, and optional status badge such as `"Tab 2/3"` or `"Float"`) into
//! 128-byte [`rune::render::Instance`] records backed by an in-compositor [`rune::text::Atlas`].
//!
//! Widths are clamped to [`MIN_LABEL_WIDTH`]..=[`MAX_LABEL_WIDTH`] and quantized to
//! [`LABEL_WIDTH_BUCKET_PX`] buckets so zoom animations maximize GPU surface and CPU layout cache
//! hits.

use std::collections::HashMap;

use kylver_core::{Rect, StashSuspendState, WindowId};
use kylver_kit::KylverLook;
use kylver_kit::fonts::register_shell_fonts_on_runtime;
use kylver_kit::icons::{self, IconName};
use rune::render::Instance;
use rune::text::Atlas;
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, row, text};

use crate::overview_card::{
    CompiledOverviewCardFrame, OverviewCardFrameSpec, build_card_frame_el,
    normalize_card_frame_size, overview_card_frame_cache_key,
};
use crate::overview_filter::{
    CompiledOverviewHud, OVERVIEW_EMPTY_STATE_HEIGHT, OVERVIEW_STASH_FILTER_KEY,
    OverviewEmptyStateSpec, OverviewFilterBarSpec, build_empty_state_el, build_filter_bar_el,
    filter_bar_height, overview_empty_state_cache_key, overview_filter_bar_cache_key,
    quantize_empty_state_width, quantize_filter_bar_width,
};
use crate::overview_ghost::{
    CompiledOverviewGhostCard, OverviewGhostCardSpec, build_ghost_card_el,
    overview_ghost_card_cache_key,
};
use crate::overview_section::{
    CompiledOverviewSectionHeader, OVERVIEW_EMPTY_WORKSPACE_HINT_HEIGHT,
    OVERVIEW_SECTION_HEADER_HEIGHT, OverviewEmptyHintKind, OverviewSectionHeaderSpec,
    build_empty_workspace_hint_el, build_section_header_el, overview_empty_hint_cache_key,
    overview_section_header_cache_key, quantize_section_header_width,
};
use crate::overview_target::{
    OVERVIEW_LAUNCH_EDIT_KEY, OVERVIEW_LAUNCH_RETRY_KEY, OverviewTargetStripSpec,
    build_target_strip_el, overview_target_strip_cache_key, target_strip_height,
    target_strip_width,
};

/// Default logical height of an overview window label pill in pixels.
pub const DEFAULT_LABEL_HEIGHT: u32 = 56;
/// Minimum allowed logical height of an overview window label pill in pixels.
pub const MIN_LABEL_HEIGHT: u32 = 36;
/// Maximum allowed logical height of an overview window label pill in pixels.
pub const MAX_LABEL_HEIGHT: u32 = 96;
/// Minimum quantized logical width of an overview window label pill in pixels.
pub const MIN_LABEL_WIDTH: u32 = 120;
/// Maximum quantized logical width of an overview window label pill in pixels.
pub const MAX_LABEL_WIDTH: u32 = 420;
/// Width bucket step in logical pixels for maximizing cache hits during zoom transitions.
pub const LABEL_WIDTH_BUCKET_PX: u32 = 16;

/// Maximum number of compiled label pills retained in the CPU-side instance cache.
const MAX_COMPILED_LABEL_CACHE: usize = 128;
/// Maximum number of compiled overview HUD pills (filter bar + empty state) retained in the
/// CPU-side instance cache.
const MAX_COMPILED_HUD_CACHE: usize = 32;
/// Maximum number of compiled overview section divider headers / empty-workspace hints retained in
/// the CPU-side instance cache.
const MAX_COMPILED_SECTION_CACHE: usize = 64;
/// Maximum number of compiled overview square card frame variants retained in the CPU-side
/// instance cache.
const MAX_COMPILED_CARD_FRAME_CACHE: usize = 32;
/// Maximum number of compiled overview ghost launcher cards retained in the CPU-side instance
/// cache.
const MAX_COMPILED_GHOST_CARD_CACHE: usize = 64;

/// Declarative specification of an overview window label pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowLabelSpec {
    /// Compositor window identifier associated with this label pill.
    pub window_id: WindowId,
    /// Primary window title text (ellipsized cleanly when wider than the pill).
    pub title: String,
    /// Secondary Wayland `app_id` or X11 class subtitle.
    pub app_id: String,
    /// Optional compact right-aligned badge pill (e.g. `"Tab 2/3"` or `"Float"`).
    pub badge: Option<String>,
    /// Optional compact muted origin tag shown in filtered row mode (e.g. `"WS 2"`,
    /// `"WS 2 · DP-2"`, `"STASH"`), rendered cleanly in the subtitle row.
    pub origin_badge: Option<String>,
    /// Optional stash suspension status badge (`Frozen` / `Suspended` / `Active`) rendered
    /// unoccluded inside the underneath label pill for stashed windows.
    pub stash_status: Option<StashSuspendState>,
    /// Available logical width in pixels (clamped to `120..=420` and quantized to 16px buckets).
    pub max_width: u32,
    /// Desired logical pill height in pixels (`0` falls back to [`DEFAULT_LABEL_HEIGHT`]).
    pub height: u32,
    /// Whether this window card is the active keyboard/overview selection.
    pub selected: bool,
    /// Whether the pointer is currently hovering this window card.
    pub hovered: bool,
}

impl Default for WindowLabelSpec {
    fn default() -> Self {
        Self {
            window_id: WindowId(0),
            title: String::new(),
            app_id: String::new(),
            badge: None,
            origin_badge: None,
            stash_status: None,
            max_width: 280,
            height: DEFAULT_LABEL_HEIGHT,
            selected: false,
            hovered: false,
        }
    }
}

/// Compiled Rune GPU instance payload for an overview window label pill.
#[derive(Debug, Clone)]
pub struct CompiledWindowLabel {
    /// Quantized logical pill width in pixels.
    pub width: u32,
    /// Effective logical pill height in pixels.
    pub height: u32,
    /// Deterministic 64-bit content hash for skipping redundant GPU redraws.
    pub cache_key: u64,
    /// Direct 128-byte Rune GPU instances referencing the engine's shared glyph [`Atlas`].
    pub instances: Vec<Instance>,
}

/// Quantizes `max_width` into `[MIN_LABEL_WIDTH, MAX_LABEL_WIDTH]` using [`LABEL_WIDTH_BUCKET_PX`]
/// steps without exceeding `max_width` when `max_width >= MIN_LABEL_WIDTH`.
#[must_use]
pub const fn quantize_label_width(max_width: u32) -> u32 {
    let clamped = if max_width < MIN_LABEL_WIDTH {
        MIN_LABEL_WIDTH
    } else if max_width > MAX_LABEL_WIDTH {
        MAX_LABEL_WIDTH
    } else {
        max_width
    };
    let bucket_offset =
        ((clamped - MIN_LABEL_WIDTH) / LABEL_WIDTH_BUCKET_PX) * LABEL_WIDTH_BUCKET_PX;
    MIN_LABEL_WIDTH + bucket_offset
}

/// Normalizes a requested label height into `[MIN_LABEL_HEIGHT, MAX_LABEL_HEIGHT]`, mapping `0`
/// to [`DEFAULT_LABEL_HEIGHT`].
#[must_use]
pub const fn normalize_label_height(height: u32) -> u32 {
    if height == 0 {
        DEFAULT_LABEL_HEIGHT
    } else if height < MIN_LABEL_HEIGHT {
        MIN_LABEL_HEIGHT
    } else if height > MAX_LABEL_HEIGHT {
        MAX_LABEL_HEIGHT
    } else {
        height
    }
}

/// Computes the deterministic 64-bit FNV-1a cache key for a label pill's visual content and styling.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "hashes all explicit visual inputs of a WindowLabelSpec deterministically"
)]
pub fn label_cache_key(
    title: &str,
    app_id: &str,
    badge: Option<&str>,
    origin_badge: Option<&str>,
    stash_status: Option<StashSuspendState>,
    width: u32,
    height: u32,
    selected: bool,
    hovered: bool,
    theme_revision: u64,
) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix_bytes = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    let mix_u32 = |h: &mut u64, v: u32| mix_bytes(h, &v.to_le_bytes());
    let mix_u64 = |h: &mut u64, v: u64| mix_bytes(h, &v.to_le_bytes());
    let mix_str = |h: &mut u64, s: &str| {
        mix_u64(h, s.len() as u64);
        mix_bytes(h, s.as_bytes());
    };

    mix_str(&mut h, title);
    mix_str(&mut h, app_id);
    if let Some(badge_text) = badge {
        mix_u32(&mut h, 1);
        mix_str(&mut h, badge_text);
    } else {
        mix_u32(&mut h, 0);
    }
    if let Some(origin_text) = origin_badge {
        mix_u32(&mut h, 1);
        mix_str(&mut h, origin_text);
    } else {
        mix_u32(&mut h, 0);
    }
    let stash_tag = match stash_status {
        None => 0_u32,
        Some(StashSuspendState::Active | StashSuspendState::StashedExempt) => 1,
        Some(StashSuspendState::WaylandSuspended) => 2,
        Some(StashSuspendState::ProcessFrozen) => 3,
    };
    mix_u32(&mut h, stash_tag);
    mix_u32(&mut h, width);
    mix_u32(&mut h, height);
    let flags = u32::from(selected) | (u32::from(hovered) << 1);
    mix_u32(&mut h, flags);
    mix_u64(&mut h, theme_revision);
    h
}

#[derive(Clone)]
struct WindowLabelView {
    title: String,
    app_id: String,
    badge: Option<String>,
    origin_badge: Option<String>,
    stash_status: Option<StashSuspendState>,
    height: u32,
    selected: bool,
    hovered: bool,
}

#[derive(Clone)]
enum LabelViewKind {
    WindowLabel(WindowLabelView),
    OverviewFilterBar {
        spec: OverviewFilterBarSpec,
        height: u32,
    },
    OverviewEmptyState {
        spec: OverviewEmptyStateSpec,
        height: u32,
    },
    OverviewTargetStrip {
        spec: OverviewTargetStripSpec,
        height: u32,
    },
    OverviewSectionHeader {
        spec: OverviewSectionHeaderSpec,
        height: u32,
    },
    OverviewEmptyWorkspaceHint {
        height: u32,
        kind: OverviewEmptyHintKind,
    },
    OverviewCardFrame {
        spec: OverviewCardFrameSpec,
        size: u32,
    },
    OverviewGhostCard {
        spec: OverviewGhostCardSpec,
        size: u32,
    },
}

#[derive(Clone)]
struct LabelViewState {
    kind: LabelViewKind,
    look: KylverLook,
}

impl Default for LabelViewState {
    fn default() -> Self {
        Self {
            kind: LabelViewKind::WindowLabel(WindowLabelView {
                title: String::new(),
                app_id: String::new(),
                badge: None,
                origin_badge: None,
                stash_status: None,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            }),
            look: KylverLook::default(),
        }
    }
}

/// Borrow the input until a cache miss requires an owned Rune view.
#[derive(Clone, Copy)]
enum OverviewView<'a> {
    FilterBar(&'a OverviewFilterBarSpec),
    EmptyState(&'a OverviewEmptyStateSpec),
    TargetStrip(&'a OverviewTargetStripSpec),
    SectionHeader(&'a OverviewSectionHeaderSpec),
    EmptyWorkspaceHint {
        width: u32,
        kind: OverviewEmptyHintKind,
    },
    CardFrame(&'a OverviewCardFrameSpec),
    GhostCard(&'a OverviewGhostCardSpec),
}

impl OverviewView<'_> {
    fn key(self, theme_revision: u64) -> ViewKey {
        match self {
            Self::FilterBar(spec) => ViewKey {
                width: quantize_filter_bar_width(spec.max_width),
                height: filter_bar_height(spec),
                cache_key: overview_filter_bar_cache_key(spec, theme_revision),
            },
            Self::EmptyState(spec) => ViewKey {
                width: quantize_empty_state_width(spec.max_width),
                height: OVERVIEW_EMPTY_STATE_HEIGHT,
                cache_key: overview_empty_state_cache_key(spec, theme_revision),
            },
            Self::TargetStrip(spec) => ViewKey {
                width: target_strip_width(spec),
                height: target_strip_height(spec),
                cache_key: overview_target_strip_cache_key(spec, theme_revision),
            },
            Self::SectionHeader(spec) => ViewKey {
                width: quantize_section_header_width(spec.width),
                height: OVERVIEW_SECTION_HEADER_HEIGHT,
                cache_key: overview_section_header_cache_key(spec, theme_revision),
            },
            Self::EmptyWorkspaceHint { width, kind } => ViewKey {
                width: quantize_section_header_width(width),
                height: OVERVIEW_EMPTY_WORKSPACE_HINT_HEIGHT,
                cache_key: overview_empty_hint_cache_key(width, kind, theme_revision),
            },
            Self::CardFrame(spec) => ViewKey::square(
                normalize_card_frame_size(spec.cell_size),
                overview_card_frame_cache_key(spec, theme_revision),
            ),
            Self::GhostCard(spec) => ViewKey::square(
                normalize_card_frame_size(spec.cell_size),
                overview_ghost_card_cache_key(spec, theme_revision),
            ),
        }
    }

    fn into_kind(self, height: u32) -> LabelViewKind {
        match self {
            Self::FilterBar(spec) => LabelViewKind::OverviewFilterBar {
                spec: spec.clone(),
                height,
            },
            Self::EmptyState(spec) => LabelViewKind::OverviewEmptyState {
                spec: spec.clone(),
                height,
            },
            Self::TargetStrip(spec) => LabelViewKind::OverviewTargetStrip {
                spec: spec.clone(),
                height,
            },
            Self::SectionHeader(spec) => LabelViewKind::OverviewSectionHeader {
                spec: spec.clone(),
                height,
            },
            Self::EmptyWorkspaceHint { kind, .. } => {
                LabelViewKind::OverviewEmptyWorkspaceHint { height, kind }
            }
            Self::CardFrame(spec) => LabelViewKind::OverviewCardFrame {
                spec: *spec,
                size: height,
            },
            Self::GhostCard(spec) => LabelViewKind::OverviewGhostCard {
                spec: spec.clone(),
                size: height,
            },
        }
    }
}

struct ViewKey {
    width: u32,
    height: u32,
    cache_key: u64,
}

impl ViewKey {
    fn square(size: u32, cache_key: u64) -> Self {
        Self {
            width: size,
            height: size,
            cache_key,
        }
    }
}

/// Each payload type owns a separate cache budget on the shared atlas.
trait CompiledView: Clone {
    const LIMIT: usize;
    fn cache(compiler: &mut LabelCompiler) -> &mut HashMap<u64, Self>;
    fn from_instances(key: ViewKey, instances: Vec<Instance>) -> Self;
}

impl CompiledView for CompiledWindowLabel {
    const LIMIT: usize = MAX_COMPILED_LABEL_CACHE;

    fn cache(compiler: &mut LabelCompiler) -> &mut HashMap<u64, Self> {
        &mut compiler.cache
    }

    fn from_instances(key: ViewKey, instances: Vec<Instance>) -> Self {
        Self {
            width: key.width,
            height: key.height,
            cache_key: key.cache_key,
            instances,
        }
    }
}

impl CompiledView for CompiledOverviewHud {
    const LIMIT: usize = MAX_COMPILED_HUD_CACHE;

    fn cache(compiler: &mut LabelCompiler) -> &mut HashMap<u64, Self> {
        &mut compiler.hud_cache
    }

    fn from_instances(key: ViewKey, instances: Vec<Instance>) -> Self {
        Self {
            width: key.width,
            height: key.height,
            cache_key: key.cache_key,
            instances,
            stash_button_rect: None,
            retry_button_rect: None,
            edit_search_button_rect: None,
        }
    }
}

impl CompiledView for CompiledOverviewSectionHeader {
    const LIMIT: usize = MAX_COMPILED_SECTION_CACHE;

    fn cache(compiler: &mut LabelCompiler) -> &mut HashMap<u64, Self> {
        &mut compiler.section_cache
    }

    fn from_instances(key: ViewKey, instances: Vec<Instance>) -> Self {
        Self {
            width: key.width,
            height: key.height,
            cache_key: key.cache_key,
            instances,
        }
    }
}

impl CompiledView for CompiledOverviewCardFrame {
    const LIMIT: usize = MAX_COMPILED_CARD_FRAME_CACHE;

    fn cache(compiler: &mut LabelCompiler) -> &mut HashMap<u64, Self> {
        &mut compiler.card_frame_cache
    }

    fn from_instances(key: ViewKey, instances: Vec<Instance>) -> Self {
        Self {
            width: key.width,
            height: key.height,
            cache_key: key.cache_key,
            instances,
        }
    }
}

impl CompiledView for CompiledOverviewGhostCard {
    const LIMIT: usize = MAX_COMPILED_GHOST_CARD_CACHE;

    fn cache(compiler: &mut LabelCompiler) -> &mut HashMap<u64, Self> {
        &mut compiler.ghost_card_cache
    }

    fn from_instances(key: ViewKey, instances: Vec<Instance>) -> Self {
        Self {
            width: key.width,
            height: key.height,
            cache_key: key.cache_key,
            instances,
        }
    }
}

/// CPU-only Rune overview chrome compiler owning the shared in-compositor glyph [`Atlas`] and
/// bounded compiled-instance caches for window label pills, section headers, square card frames,
/// and overview HUD surfaces.
pub(crate) struct LabelCompiler {
    // Keep the large Rune runtime off the stack when moving compositor startup state.
    runtime: Box<Runtime<LabelViewState>>,
    fonts_synced_revision: Option<u64>,
    last_atlas_resets: u64,
    last_theme_revision: u64,
    cache: HashMap<u64, CompiledWindowLabel>,
    hud_cache: HashMap<u64, CompiledOverviewHud>,
    section_cache: HashMap<u64, CompiledOverviewSectionHeader>,
    card_frame_cache: HashMap<u64, CompiledOverviewCardFrame>,
    ghost_card_cache: HashMap<u64, CompiledOverviewGhostCard>,
}

impl LabelCompiler {
    pub(crate) fn new(look: &KylverLook, theme_revision: u64) -> Self {
        let initial = LabelViewState {
            look: look.clone(),
            ..LabelViewState::default()
        };
        let mut runtime = Runtime::new(
            initial,
            render_label_view,
            (280.0, DEFAULT_LABEL_HEIGHT as f32),
            Env::new(true, 1.0),
        );
        // Keep glyph and SVG icon rasterization 100% CPU-side into `runtime.text.atlas.data`.
        runtime.set_font_smoothing(FontSmoothing::Off);
        runtime.set_transparent(true);
        let last_atlas_resets = runtime.text.atlas.resets();

        Self {
            runtime: Box::new(runtime),
            fonts_synced_revision: None,
            last_atlas_resets,
            last_theme_revision: theme_revision,
            cache: HashMap::new(),
            hud_cache: HashMap::new(),
            section_cache: HashMap::new(),
            card_frame_cache: HashMap::new(),
            ghost_card_cache: HashMap::new(),
        }
    }

    /// Returns a shared reference to the CPU-rasterized Rune glyph and icon [`Atlas`].
    pub(crate) fn glyph_atlas(&self) -> &Atlas {
        &self.runtime.text.atlas
    }

    #[cfg(test)]
    pub(crate) fn cache_len(&self) -> usize {
        self.cache.len()
    }

    #[cfg(test)]
    pub(crate) fn hud_cache_len(&self) -> usize {
        self.hud_cache.len()
    }

    #[cfg(test)]
    pub(crate) fn section_cache_len(&self) -> usize {
        self.section_cache.len()
    }

    #[cfg(test)]
    pub(crate) fn card_frame_cache_len(&self) -> usize {
        self.card_frame_cache.len()
    }

    #[cfg(test)]
    pub(crate) fn ghost_card_cache_len(&self) -> usize {
        self.ghost_card_cache.len()
    }

    fn clear_caches(&mut self) {
        self.cache.clear();
        self.hud_cache.clear();
        self.section_cache.clear();
        self.card_frame_cache.clear();
        self.ghost_card_cache.clear();
    }

    fn prepare_runtime(&mut self, look: &KylverLook, theme_revision: u64) {
        if self.last_theme_revision != theme_revision {
            self.clear_caches();
            self.last_theme_revision = theme_revision;
        }
        let current_resets = self.runtime.text.atlas.resets();
        if current_resets != self.last_atlas_resets {
            self.clear_caches();
            self.last_atlas_resets = current_resets;
        }

        if self.fonts_synced_revision != Some(theme_revision) {
            let _ = register_shell_fonts_on_runtime(&mut self.runtime, Some(&look.families));
            self.fonts_synced_revision = Some(theme_revision);
        }
    }

    fn compile_overview<T: CompiledView>(
        &mut self,
        view: OverviewView<'_>,
        look: &KylverLook,
        theme_revision: u64,
    ) -> T {
        self.prepare_runtime(look, theme_revision);
        let key = view.key(theme_revision);
        let height = key.height;
        self.compile_cached(key, look, || view.into_kind(height))
    }

    fn compile_cached<T: CompiledView>(
        &mut self,
        key: ViewKey,
        look: &KylverLook,
        kind: impl FnOnce() -> LabelViewKind,
    ) -> T {
        let cache_key = key.cache_key;
        if let Some(cached) = T::cache(self).get(&cache_key) {
            return cached.clone();
        }

        // Rendering can reset the shared atlas and clear every cache.
        let instances = self.render_view((key.width, key.height), kind(), look);
        let compiled = T::from_instances(key, instances);
        let entries = T::cache(self);
        if entries.len() >= T::LIMIT {
            entries.clear();
        }
        entries.insert(cache_key, compiled.clone());
        compiled
    }

    fn render_view(
        &mut self,
        (width, height): (u32, u32),
        kind: LabelViewKind,
        look: &KylverLook,
    ) -> Vec<Instance> {
        let next_state = LabelViewState {
            kind,
            look: look.clone(),
        };
        self.runtime
            .set_viewport((width as f32, height as f32), 1.0);
        let _ = self.runtime.update_if(|state, tx| {
            *state = next_state;
            tx.settle();
            true
        });
        let _ = self.runtime.frame(0.0);

        let after_resets = self.runtime.text.atlas.resets();
        if after_resets != self.last_atlas_resets {
            self.clear_caches();
            self.last_atlas_resets = after_resets;
        }

        self.runtime.instances.clone()
    }

    /// Compiles `spec` against `look` at `theme_revision`, reusing cached instances whenever the
    /// content hash and atlas epoch match.
    pub(crate) fn compile(
        &mut self,
        spec: &WindowLabelSpec,
        look: &KylverLook,
        theme_revision: u64,
    ) -> CompiledWindowLabel {
        self.prepare_runtime(look, theme_revision);

        let width = quantize_label_width(spec.max_width);
        let height = normalize_label_height(spec.height);
        let badge = spec
            .badge
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let origin_badge = spec
            .origin_badge
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let cache_key = label_cache_key(
            &spec.title,
            &spec.app_id,
            badge,
            origin_badge,
            spec.stash_status,
            width,
            height,
            spec.selected,
            spec.hovered,
            theme_revision,
        );

        self.compile_cached(
            ViewKey {
                width,
                height,
                cache_key,
            },
            look,
            || {
                LabelViewKind::WindowLabel(WindowLabelView {
                    title: spec.title.clone(),
                    app_id: spec.app_id.clone(),
                    badge: badge.map(str::to_owned),
                    origin_badge: origin_badge.map(str::to_owned),
                    stash_status: spec.stash_status,
                    height,
                    selected: spec.selected,
                    hovered: spec.hovered,
                })
            },
        )
    }

    /// Compiles an overview live-filter bar pill on the shared Rune runtime and glyph atlas.
    pub(crate) fn compile_overview_filter_bar(
        &mut self,
        spec: &OverviewFilterBarSpec,
        look: &KylverLook,
        theme_revision: u64,
    ) -> CompiledOverviewHud {
        self.prepare_runtime(look, theme_revision);
        let key = OverviewView::FilterBar(spec).key(theme_revision);
        let cache_key = key.cache_key;
        if let Some(cached) = self.hud_cache.get(&cache_key) {
            return cached.clone();
        }
        let kind = OverviewView::FilterBar(spec).into_kind(key.height);
        let instances = self.render_view((key.width, key.height), kind, look);
        let stash_button_rect = self
            .runtime
            .elements()
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some(OVERVIEW_STASH_FILTER_KEY))
            .map(|el| Rect::new(el.rect[0], el.rect[1], el.rect[2], el.rect[3]));
        let compiled = CompiledOverviewHud {
            width: key.width,
            height: key.height,
            cache_key,
            instances,
            stash_button_rect,
            retry_button_rect: None,
            edit_search_button_rect: None,
        };
        if self.hud_cache.len() >= MAX_COMPILED_HUD_CACHE {
            self.hud_cache.clear();
        }
        self.hud_cache.insert(cache_key, compiled.clone());
        compiled
    }

    /// Compiles an overview empty-state HUD pill on the shared Rune runtime and glyph atlas.
    pub(crate) fn compile_overview_empty_state(
        &mut self,
        spec: &OverviewEmptyStateSpec,
        look: &KylverLook,
        theme_revision: u64,
    ) -> CompiledOverviewHud {
        self.compile_overview(OverviewView::EmptyState(spec), look, theme_revision)
    }

    fn element_rect(&self, key: &str) -> Option<Rect> {
        self.runtime
            .elements()
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some(key))
            .map(|el| Rect::new(el.rect[0], el.rect[1], el.rect[2], el.rect[3]))
    }

    pub(crate) fn compile_overview_target_strip(
        &mut self,
        spec: &OverviewTargetStripSpec,
        look: &KylverLook,
        theme_revision: u64,
    ) -> CompiledOverviewHud {
        self.prepare_runtime(look, theme_revision);
        let key = OverviewView::TargetStrip(spec).key(theme_revision);
        let cache_key = key.cache_key;
        if let Some(cached) = self.hud_cache.get(&cache_key) {
            return cached.clone();
        }
        let kind = OverviewView::TargetStrip(spec).into_kind(key.height);
        let instances = self.render_view((key.width, key.height), kind, look);
        let (retry_button_rect, edit_search_button_rect) = if spec.launch_failure.is_some() {
            (
                self.element_rect(OVERVIEW_LAUNCH_RETRY_KEY),
                self.element_rect(OVERVIEW_LAUNCH_EDIT_KEY),
            )
        } else {
            (None, None)
        };
        let compiled = CompiledOverviewHud {
            width: key.width,
            height: key.height,
            cache_key,
            instances,
            stash_button_rect: None,
            retry_button_rect,
            edit_search_button_rect,
        };
        if self.hud_cache.len() >= MAX_COMPILED_HUD_CACHE {
            self.hud_cache.clear();
        }
        self.hud_cache.insert(cache_key, compiled.clone());
        compiled
    }

    /// Compiles an overview section divider header on the shared Rune runtime and glyph atlas.
    pub(crate) fn compile_overview_section_header(
        &mut self,
        spec: &OverviewSectionHeaderSpec,
        look: &KylverLook,
        theme_revision: u64,
    ) -> CompiledOverviewSectionHeader {
        self.compile_overview(OverviewView::SectionHeader(spec), look, theme_revision)
    }

    /// Compiles the compact inline empty-workspace hint strip on the shared Rune runtime and
    /// glyph atlas.
    pub(crate) fn compile_overview_empty_hint(
        &mut self,
        (width, kind): (u32, OverviewEmptyHintKind),
        look: &KylverLook,
        theme_revision: u64,
    ) -> CompiledOverviewSectionHeader {
        self.compile_overview(
            OverviewView::EmptyWorkspaceHint { width, kind },
            look,
            theme_revision,
        )
    }

    /// Compiles a uniform square overview card frame variant on the shared Rune runtime and
    /// glyph atlas.
    pub(crate) fn compile_overview_card_frame(
        &mut self,
        spec: &OverviewCardFrameSpec,
        look: &KylverLook,
        theme_revision: u64,
    ) -> CompiledOverviewCardFrame {
        self.compile_overview(OverviewView::CardFrame(spec), look, theme_revision)
    }

    /// Compiles a uniform square overview ghost launcher card on the shared Rune runtime and
    /// glyph atlas.
    pub(crate) fn compile_overview_ghost_card(
        &mut self,
        spec: &OverviewGhostCardSpec,
        look: &KylverLook,
        theme_revision: u64,
    ) -> CompiledOverviewGhostCard {
        self.compile_overview(OverviewView::GhostCard(spec), look, theme_revision)
    }
}

fn render_label_view(state: &LabelViewState, _cx: &mut Cx<LabelViewState>) -> El {
    match &state.kind {
        LabelViewKind::WindowLabel(label) => render_window_label_el(&state.look, label),
        LabelViewKind::OverviewFilterBar { spec, height } => {
            build_filter_bar_el(&state.look, spec, *height)
        }
        LabelViewKind::OverviewEmptyState { spec, height } => {
            build_empty_state_el(&state.look, spec, *height)
        }
        LabelViewKind::OverviewTargetStrip { spec, height } => {
            build_target_strip_el(&state.look, spec, *height)
        }
        LabelViewKind::OverviewSectionHeader { spec, height } => {
            build_section_header_el(&state.look, spec, *height)
        }
        LabelViewKind::OverviewEmptyWorkspaceHint { height, kind } => {
            build_empty_workspace_hint_el(&state.look, *height, *kind)
        }
        LabelViewKind::OverviewCardFrame { spec, size } => {
            build_card_frame_el(&state.look, spec, *size)
        }
        LabelViewKind::OverviewGhostCard { spec, size } => {
            build_ghost_card_el(&state.look, spec, *size)
        }
    }
}

fn render_window_label_el(look: &KylverLook, label: &WindowLabelView) -> El {
    let pill_h = label.height as f32;
    let pill_radius = look.round(11.0).min(pill_h * 0.5);

    let (bg_fill, border_width, border_color) = if label.selected {
        (
            look.transparency.panel_fill(look.bg_elevated),
            2.0,
            look.border_accent,
        )
    } else if label.hovered {
        (
            panel_translucent(look.bg_raised, 0.92),
            1.0,
            look.border_subtle,
        )
    } else {
        (
            panel_translucent(look.bg_raised, 0.84),
            1.0,
            look.border_subtle.alpha(0.55),
        )
    };

    let readable_app = icons::readable_app_name(&label.app_id);
    let primary_title = if !label.title.trim().is_empty() {
        label.title.trim().to_owned()
    } else if !readable_app.is_empty() {
        readable_app.to_owned()
    } else {
        "Window".to_owned()
    };
    let show_app_subtitle =
        !readable_app.is_empty() && !readable_app.eq_ignore_ascii_case(&primary_title);

    let icon_tile = build_icon_badge(look, &label.app_id, &primary_title, label.selected);

    let text_col = build_label_text(
        look,
        label,
        primary_title,
        show_app_subtitle.then_some(readable_app),
    );

    let mut pill = row()
        .w_full()
        .h_full()
        .px(10.0)
        .gap(9.0)
        .items_center()
        .radius(pill_radius)
        .clip_rounded(pill_radius)
        .fill(bg_fill)
        .border(border_width, border_color)
        .child(icon_tile)
        .child(text_col);

    if let Some(badge_text) = label.badge.as_deref() {
        pill = pill.child(build_badge_pill(look, badge_text, label.selected));
    }

    pill
}

fn build_label_text(
    look: &KylverLook,
    label: &WindowLabelView,
    primary_title: String,
    subtitle: Option<&str>,
) -> El {
    let kit = &look.kit;
    let title_style = TextStyle {
        size: 13.0,
        weight: 600.0,
        ..kit.ty.ui_medium
    }
    .lh(17.0);
    let subtitle_style = TextStyle {
        size: 11.0,
        weight: 400.0,
        ..kit.ty.small
    }
    .lh(14.0);

    let mut text_col = col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(
        text(primary_title)
            .font(title_style)
            .color(look.text_strong)
            .truncate(),
    );

    if let Some(sub_row) = build_label_sub_row(look, label, subtitle_style, subtitle) {
        text_col = text_col.child(sub_row);
    }

    text_col
}

fn build_label_sub_row(
    look: &KylverLook,
    label: &WindowLabelView,
    subtitle_style: TextStyle,
    subtitle: Option<&str>,
) -> Option<El> {
    let meta_row = build_label_meta_row(
        look,
        subtitle_style,
        subtitle,
        label.origin_badge.as_deref(),
    );
    if label.stash_status.is_none() && meta_row.is_none() {
        return None;
    }
    let mut sub_row = row().w_full().min_w(0.0).items_center().gap(6.0);
    if let Some(st) = label.stash_status {
        sub_row = sub_row.child(build_stash_status_chip(look, st));
    }
    if let Some(meta) = meta_row {
        sub_row = sub_row.child(meta);
    }
    Some(sub_row)
}

fn build_label_meta_row(
    look: &KylverLook,
    subtitle_style: TextStyle,
    subtitle: Option<&str>,
    origin: Option<&str>,
) -> Option<El> {
    if subtitle.is_none() && origin.is_none() {
        return None;
    }
    let mut meta_row = row().grow(1.0).shrink().min_w(0.0).items_center().gap(4.0);
    if let Some(sub) = subtitle {
        meta_row = meta_row.child(
            text(sub.to_owned())
                .font(subtitle_style)
                .color(look.text_muted)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    }
    if let Some(origin_text) = origin {
        if subtitle.is_some() {
            meta_row = meta_row.child(
                text("·".to_owned())
                    .font(subtitle_style)
                    .color(look.text_muted),
            );
        }
        meta_row = meta_row.child(
            text(origin_text.to_owned())
                .font(subtitle_style)
                .color(look.text_muted),
        );
    }
    Some(meta_row)
}

fn build_stash_status_chip(look: &KylverLook, suspend_state: StashSuspendState) -> El {
    let kit = &look.kit;
    let (icon, label, fill, border, fg) = match suspend_state {
        StashSuspendState::ProcessFrozen => (
            IconName::Moon,
            "Frozen",
            kit.alpha(look.accent, 0.16),
            kit.alpha(look.border_accent, 0.45),
            look.text_accent,
        ),
        StashSuspendState::WaylandSuspended => (
            IconName::Pause,
            "Suspended",
            look.fill.muted,
            look.border_subtle.alpha(0.75),
            look.text_muted,
        ),
        StashSuspendState::StashedExempt | StashSuspendState::Active => (
            IconName::Activity,
            "Active",
            kit.alpha(look.text_success, 0.16),
            kit.alpha(look.text_success, 0.45),
            look.text_success,
        ),
    };

    row()
        .h(16.0)
        .px(5.0)
        .gap(3.0)
        .items_center()
        .radius(look.round(4.0))
        .fill(fill)
        .border(1.0, border)
        .a11y_hidden()
        .child(look.icon_el(icon, 9.5, fg))
        .child(
            text(label)
                .font(TextStyle {
                    size: 9.5,
                    weight: 600.0,
                    ..kit.ty.small_medium
                })
                .color(fg),
        )
}

fn build_icon_badge(look: &KylverLook, app_id: &str, title: &str, selected: bool) -> El {
    let kit = &look.kit;
    let icon_spec = icons::resolve_app_icon("", app_id, title, false, false, false);
    let tile_radius = look.round(6.0);

    if icon_spec.branded_tile {
        return row()
            .w(28.0)
            .h(28.0)
            .center()
            .radius(tile_radius)
            .fill(look.accent)
            .a11y_hidden()
            .child(icons::render_icon(icon_spec.art, 16.0, kit.c.text_inverse));
    }

    let tile_fill = if selected {
        kit.alpha(look.accent, 0.22)
    } else {
        look.fill.tile
    };
    let icon_color = if selected {
        look.text_accent
    } else if icon_spec.name == IconName::AppWindow {
        look.text_muted
    } else {
        look.text_base
    };

    row()
        .w(28.0)
        .h(28.0)
        .center()
        .radius(tile_radius)
        .fill(tile_fill)
        .a11y_hidden()
        .child(icons::render_icon(icon_spec.art, 16.0, icon_color))
}

fn build_badge_pill(look: &KylverLook, label: &str, selected: bool) -> El {
    let kit = &look.kit;
    let (fill, border, fg) = if selected {
        (
            kit.alpha(look.accent, 0.18),
            kit.alpha(look.border_accent, 0.45),
            look.text_accent,
        )
    } else {
        (
            look.fill.muted,
            look.border_subtle.alpha(0.75),
            look.text_muted,
        )
    };

    row()
        .h(20.0)
        .px(7.0)
        .center()
        .radius(look.round(5.0))
        .fill(fill)
        .border(1.0, border)
        .a11y_hidden()
        .child(
            text(label.to_owned())
                .font(TextStyle {
                    size: 10.0,
                    weight: 600.0,
                    ..kit.ty.small_medium
                })
                .color(fg),
        )
}

pub(crate) fn panel_translucent(base: Color, opacity: f32) -> Color {
    let a = if base.a.is_finite() {
        (base.a * opacity).clamp(0.0, 1.0)
    } else {
        opacity.clamp(0.0, 1.0)
    };
    Color { a, ..base }
}
