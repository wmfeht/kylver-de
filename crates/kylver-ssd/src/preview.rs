// SPDX-License-Identifier: MIT

use kylver_core::WindowDecorationContext;
use kylver_kit::KylverLook;
use kylver_tokens::SemanticTokens;
use rune::El;

use crate::ThemeRef;
use crate::policy::{SsdMetrics, SsdWindowSpec};
use crate::renderer::{SsdViewState, build_ssd_el, quantize_px};
use crate::resolve::ResolvedDecoration;
use crate::window_style_bridge::resolve_window_decoration;

#[must_use]
pub fn build_ssd_preview_el(
    spec: &SsdWindowSpec,
    tokens: &SemanticTokens,
    draw_border: bool,
) -> El {
    let width = quantize_px(spec.pose.rect.width).max(1) as f32;
    let height = quantize_px(spec.pose.rect.height).max(1) as f32;
    let state = SsdViewState {
        chrome_mode: spec.chrome_mode,
        chrome: spec.chrome.clone(),
        state: spec.state,
        width,
        height,
        title: spec.title.clone(),
        app_id: spec.app_id.clone(),
        is_floating: spec.is_floating,
        is_maximized: spec.is_maximized,
        draw_border,
        tabs: spec.tabs.clone(),
        hovered_zone: spec.hovered_zone,
        metrics: SsdMetrics::from_tokens_and_chrome(tokens, &spec.chrome),
        look: KylverLook::from_tokens_with_focus(tokens, spec.state.is_active()),
    };
    build_ssd_el(&state)
}

#[must_use]
pub fn resolve_preview_decoration(
    ctx: &WindowDecorationContext<'_>,
    theme: ThemeRef<'_>,
    look: &KylverLook,
) -> ResolvedDecoration {
    resolve_window_decoration(ctx, theme, look)
}
