// SPDX-License-Identifier: MIT

use kylver_tokens::{
    BorderEdges, BorderEffect, BorderPlacement, BorderStyleOverride, GlowLayerOverride,
    GlowPlacement, GlowStyleOverride, ShadowLayerOverride, ShadowStyleOverride, StyleColorRef,
    WindowStyleField, WindowStyleState, WindowStylesOverride,
};

use super::{CustomColorPickerState, SettingsState};

#[derive(Clone, Debug, PartialEq)]
pub struct WindowStylesUiState {
    pub editor_open: bool,
    pub selected_state: WindowStyleState,
    pub selected_glow_layer: usize,
    pub custom_color_modal: Option<CustomColorPickerState>,
}

impl Default for WindowStylesUiState {
    fn default() -> Self {
        Self {
            editor_open: false,
            selected_state: WindowStyleState::Dragging,
            selected_glow_layer: 0,
            custom_color_modal: None,
        }
    }
}

impl SettingsState {
    pub fn open_window_styles_editor(&mut self, state: WindowStyleState) {
        self.window_styles_ui.editor_open = true;
        self.window_styles_ui.selected_state = state;
        self.window_styles_ui.selected_glow_layer = 0;
        self.window_styles_ui.custom_color_modal = None;
        self.open_choice = None;
        self.nav.page_scroll.pending_offset = Some(0.0);
    }

    pub fn close_window_styles_editor(&mut self) {
        self.window_styles_ui.editor_open = false;
        self.window_styles_ui.custom_color_modal = None;
        self.open_choice = None;
        self.nav.page_scroll.pending_offset = Some(0.0);
    }

    pub fn select_window_style_state(&mut self, state: WindowStyleState) {
        self.window_styles_ui.selected_state = state;
        self.window_styles_ui.selected_glow_layer = 0;
        self.window_styles_ui.custom_color_modal = None;
        self.open_choice = None;
    }

    pub fn select_window_style_glow_layer(&mut self, index: usize) {
        self.window_styles_ui.selected_glow_layer = index;
        self.open_choice = None;
    }

    pub fn edit_at_rest_style(&mut self) {
        self.select_window_style_state(WindowStyleState::AtRest);
    }

    pub fn set_window_style_use_at_rest(&mut self, use_at_rest: bool) {
        let state = self.window_styles_ui.selected_state;
        if state.can_use_at_rest() {
            self.mutate_window_styles(|s| s.for_state_mut(state).use_at_rest = Some(use_at_rest));
        }
    }

    pub fn set_window_style_border_enabled(&mut self, enabled: bool) {
        self.edit_border(|b| b.enabled = Some(enabled));
    }

    pub fn set_window_style_border_color(&mut self, color: StyleColorRef) {
        self.open_choice = None;
        self.edit_border(|b| b.color = Some(color));
    }

    pub fn set_window_style_border_thickness(&mut self, thickness: f32) {
        self.edit_border(|b| b.thickness = Some(thickness.clamp(0.0, 16.0)));
    }

    pub fn set_window_style_border_opacity(&mut self, opacity_pct: f32) {
        self.edit_border(|b| b.opacity = Some((opacity_pct / 100.0).clamp(0.0, 1.0)));
    }

    pub fn set_window_style_border_placement(&mut self, placement: BorderPlacement) {
        self.open_choice = None;
        self.edit_border(|b| b.placement = Some(placement));
    }

    pub fn set_window_style_border_edges(&mut self, edges: BorderEdges) {
        self.open_choice = None;
        self.edit_border(|b| b.edges = Some(edges));
    }

    pub fn set_window_style_border_effect(&mut self, effect: BorderEffect) {
        self.open_choice = None;
        self.edit_border(|b| b.effect = Some(effect));
    }

    pub fn set_window_style_glow_enabled(&mut self, enabled: bool) {
        let state = self.window_styles_ui.selected_state;
        self.mutate_window_styles(|s| {
            s.for_state_mut(state)
                .glow
                .get_or_insert_with(GlowStyleOverride::default)
                .enabled = Some(enabled);
        });
    }

    pub fn set_window_style_glow_color(&mut self, idx: usize, color: StyleColorRef) {
        self.open_choice = None;
        self.edit_glow_layer(idx, |g| g.color = Some(color));
    }

    pub fn set_window_style_glow_placement(&mut self, idx: usize, placement: GlowPlacement) {
        self.open_choice = None;
        self.edit_glow_layer(idx, |g| g.placement = Some(placement));
    }

    pub fn set_window_style_glow_opacity(&mut self, idx: usize, opacity_pct: f32) {
        self.edit_glow_layer(idx, |g| {
            g.opacity = Some((opacity_pct / 100.0).clamp(0.0, 1.0))
        });
    }

    pub fn set_window_style_glow_blur(&mut self, idx: usize, blur: f32) {
        self.edit_glow_layer(idx, |g| g.blur = Some(blur.clamp(0.0, 64.0)));
    }

    pub fn set_window_style_glow_spread(&mut self, idx: usize, spread: f32) {
        self.edit_glow_layer(idx, |g| g.spread = Some(spread.clamp(-16.0, 32.0)));
    }

    pub fn set_window_style_shadow_enabled(&mut self, enabled: bool) {
        let state = self.window_styles_ui.selected_state;
        self.mutate_window_styles(|s| {
            s.for_state_mut(state)
                .shadow
                .get_or_insert_with(ShadowStyleOverride::default)
                .enabled = Some(enabled);
        });
    }

    pub fn set_window_style_shadow_color(&mut self, color: StyleColorRef) {
        self.open_choice = None;
        self.edit_shadow_primary(|s| s.color = Some(color));
    }

    pub fn set_window_style_shadow_opacity(&mut self, opacity_pct: f32) {
        self.edit_shadow_primary(|s| s.opacity = Some((opacity_pct / 100.0).clamp(0.0, 1.0)));
    }

    pub fn set_window_style_shadow_blur(&mut self, blur: f32) {
        self.edit_shadow_primary(|s| s.blur = Some(blur.clamp(0.0, 96.0)));
    }

    pub fn set_window_style_shadow_spread(&mut self, spread: f32) {
        self.edit_shadow_primary(|s| s.spread = Some(spread.clamp(-24.0, 32.0)));
    }

    pub fn set_window_style_shadow_offset_x(&mut self, offset_x: f32) {
        self.edit_shadow_primary(|s| s.offset_x = Some(offset_x.clamp(-48.0, 48.0)));
    }

    pub fn set_window_style_shadow_offset_y(&mut self, offset_y: f32) {
        self.edit_shadow_primary(|s| s.offset_y = Some(offset_y.clamp(-48.0, 48.0)));
    }

    pub fn reset_window_style_field(&mut self, field: WindowStyleField) {
        let state = self.window_styles_ui.selected_state;
        let base = self
            .theme_snapshot
            .tokens
            .window_styles
            .defaults
            .for_state(state)
            .clone();
        self.mutate_window_styles(|styles| {
            let slot = match state {
                WindowStyleState::AtRest => styles.at_rest.as_mut(),
                WindowStyleState::Focused => styles.focused.as_mut(),
                WindowStyleState::Dragging => styles.dragging.as_mut(),
                WindowStyleState::Moving => styles.moving.as_mut(),
            };
            if let Some(st) = slot {
                st.reset_field_with_base(field, Some(&base));
            }
        });
    }

    pub fn reset_selected_window_style(&mut self) {
        let state = self.window_styles_ui.selected_state;
        self.mutate_window_styles(|styles| styles.clear_state(state));
    }

    fn edit_border(&mut self, edit: impl FnOnce(&mut BorderStyleOverride)) {
        let state = self.window_styles_ui.selected_state;
        self.mutate_window_styles(|styles| {
            let border = styles
                .for_state_mut(state)
                .border
                .get_or_insert_with(BorderStyleOverride::default);
            edit(border);
        });
    }

    fn edit_glow_layer(&mut self, idx: usize, edit: impl FnOnce(&mut GlowLayerOverride)) {
        let state = self.window_styles_ui.selected_state;
        let base_glow = self
            .theme_snapshot
            .tokens
            .window_styles
            .defaults
            .for_state(state)
            .glow
            .clone();
        self.mutate_window_styles(|styles| {
            let glow = styles
                .for_state_mut(state)
                .glow
                .get_or_insert_with(GlowStyleOverride::default);
            materialize_glow_named_slot(glow, idx, &base_glow);
            edit(glow.layer_override_mut(idx));
        });
    }

    fn edit_shadow_primary(&mut self, edit: impl FnOnce(&mut ShadowLayerOverride)) {
        let state = self.window_styles_ui.selected_state;
        self.mutate_window_styles(|styles| {
            let shadow = styles
                .for_state_mut(state)
                .shadow
                .get_or_insert_with(ShadowStyleOverride::default);
            if let Some(first) = shadow.layers.first_mut() {
                shadow.primary.merge_from(first);
                *first = ShadowLayerOverride::default();
                while shadow
                    .layers
                    .last()
                    .is_some_and(ShadowLayerOverride::is_empty)
                {
                    shadow.layers.pop();
                }
            }
            edit(&mut shadow.primary);
        });
    }

    fn mutate_window_styles(&mut self, mutate: impl FnOnce(&mut WindowStylesOverride)) {
        let mut styles = self.theme_snapshot.tokens.window_styles.overrides.clone();
        mutate(&mut styles);
        let mut normalized = styles.normalized();
        normalized.prune_matching_defaults(&self.theme_snapshot.tokens.window_styles.defaults);
        self.record_host_result(self.host.save_window_styles(&normalized), None);
        self.refresh_from_host();
    }
}

fn materialize_glow_named_slot(
    glow: &mut GlowStyleOverride,
    idx: usize,
    base_glow: &kylver_tokens::GlowStyleConfig,
) {
    let fallbacks = glow.resolved_layer_fallbacks(base_glow);
    let base_placement = fallbacks
        .get(idx)
        .map_or(GlowPlacement::Outer, |l| l.placement);
    let preserve_sibling_inner =
        idx == 0 && base_placement == GlowPlacement::Outer && base_glow.layers.is_empty();
    if preserve_sibling_inner {
        let sibling = glow.inner.take();
        merge_glow_slot_into_layer(glow, 1, sibling, true);
    }
    let slot = take_glow_named_slot(glow, idx, base_placement);
    let force_inner = base_placement == GlowPlacement::Inner
        && !base_glow
            .layers
            .get(idx)
            .is_some_and(|l| l.placement == GlowPlacement::Inner);
    merge_glow_slot_into_layer(glow, idx, slot, force_inner);
}

fn take_glow_named_slot(
    glow: &mut GlowStyleOverride,
    idx: usize,
    base_placement: GlowPlacement,
) -> Option<GlowLayerOverride> {
    match (idx, base_placement) {
        (0, GlowPlacement::Outer) => glow.outer.take(),
        (_, GlowPlacement::Inner) => glow.inner.take(),
        _ => None,
    }
}

fn merge_glow_slot_into_layer(
    glow: &mut GlowStyleOverride,
    idx: usize,
    slot: Option<GlowLayerOverride>,
    force_inner: bool,
) {
    let Some(mut merged) = slot else {
        return;
    };
    if force_inner {
        merged.placement.get_or_insert(GlowPlacement::Inner);
    }
    if let Some(existing) = glow.layers.get(idx) {
        merged.merge_from(existing);
    }
    *glow.layer_override_mut(idx) = merged;
}
