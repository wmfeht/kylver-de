// SPDX-License-Identifier: MIT

//! Translate local Rune layout into monitor coordinates and resolve hover anchors.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use kylver_shell_core::{
    BarAnchorRegistry, BarSection, BarWidgetAnchor, LogicalRect, ShellAction, SurfaceContext,
    translate_bar_rect_to_monitor_with_bleed,
};
use rune::{El, Tx};

use super::StatusBarActionSink;
use super::layout::{BarLayout, valid_local_rect};
use super::render::BarRenderCtx;

pub(super) type LocalRects = Arc<Mutex<HashMap<String, LogicalRect>>>;

#[derive(Clone)]
pub(super) struct BarAnchorTransform {
    surface_layout: Option<BarLayout>,
    floating: bool,
    output_size: (f32, f32),
    bleed_px: f32,
    monitor_name: Option<String>,
    monitor_global_id: Option<u32>,
}

impl BarAnchorTransform {
    pub(super) fn new(
        ctx: &SurfaceContext,
        surface_layout: Option<BarLayout>,
        bleed_px: f32,
    ) -> Self {
        Self {
            surface_layout,
            floating: ctx.snapshot.config.bar.floating,
            output_size: ctx.output_size(),
            bleed_px,
            monitor_name: ctx.output_name().map(str::to_owned),
            monitor_global_id: ctx.output.as_ref().map(|o| o.global_name),
        }
    }

    fn translate(&self, local: LogicalRect) -> LogicalRect {
        let Some(layout) = self.surface_layout else {
            return local;
        };
        translate_bar_rect_to_monitor_with_bleed(
            local,
            layout.edge,
            layout.thickness,
            self.floating.then_some(layout.margins),
            self.output_size,
            self.bleed_px,
        )
    }

    pub(super) fn translate_local_rect(&self, rect: [f32; 4]) -> Option<LogicalRect> {
        valid_local_rect(rect).map(|local| self.translate(local))
    }

    pub(super) fn record(&self, registry: &BarAnchorRegistry, key: &str, local: LogicalRect) {
        let (section, order, has_panel) = builtin_bar_anchor_meta(key);
        registry.record(BarWidgetAnchor {
            owner_id: key.to_owned(),
            monitor_name: self.monitor_name.as_deref().unwrap_or("primary").to_owned(),
            monitor_global_id: self.monitor_global_id,
            section,
            order,
            rect: self.translate(local),
            has_panel,
        });
    }

    fn lookup(&self, registry: &BarAnchorRegistry, key: &str) -> Option<LogicalRect> {
        registry
            .get(self.monitor_name.as_deref(), self.monitor_global_id, key)
            .map(|entry| entry.rect)
    }
}

fn builtin_bar_anchor_meta(key: &str) -> (BarSection, usize, bool) {
    if key == "bar-launcher-btn" {
        return (BarSection::Left, 0, true);
    }
    if let Some(ws_str) = key.strip_prefix("bar-ws-")
        && let Ok(ws_num) = ws_str.parse::<usize>()
    {
        return (BarSection::Left, ws_num, false);
    }
    match key {
        "bar-active-window" => (BarSection::CenterBegin, 0, false),
        "bar-clock" => (BarSection::Center, 0, false),
        _ => (BarSection::Right, 100, false),
    }
}

fn cached_rect(cache: Option<&LocalRects>, key: &str) -> Option<LogicalRect> {
    cache?
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(key)
        .copied()
}

/// Layout and hover callbacks share the last valid rect. ComponentHost also
/// needs the persistent cache when Rune rebuilds without firing on_layout.
#[derive(Clone)]
struct ControlAnchor {
    key: String,
    local: Arc<Mutex<Option<LogicalRect>>>,
    cache: Option<LocalRects>,
    registry: Option<Arc<BarAnchorRegistry>>,
    transform: BarAnchorTransform,
}

impl ControlAnchor {
    fn on_layout(&self, sink: &mut impl StatusBarActionSink, rect: [f32; 4]) {
        sink.record_layout(&self.key, rect);
        let Some(local) = valid_local_rect(rect) else {
            return;
        };
        *self
            .local
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(local);
        if let Some(cache) = &self.cache {
            cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(self.key.clone(), local);
        }
        if !sink.handles_bar_anchor_registry()
            && let Some(registry) = &self.registry
        {
            self.transform.record(registry, &self.key, local);
        }
    }

    fn tooltip_rect(&self, sink: &impl StatusBarActionSink) -> Option<LogicalRect> {
        if let Some(rect) = sink.translated_layout_rect(&self.key) {
            return Some(rect);
        }
        let local = (*self
            .local
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
        .or_else(|| cached_rect(self.cache.as_ref(), &self.key));
        local
            .map(|rect| self.transform.translate(rect))
            .or_else(|| self.transform.lookup(self.registry.as_ref()?, &self.key))
    }

    fn on_hover(&self, sink: &mut impl StatusBarActionSink, hovered: bool, text: &str) {
        if hovered {
            let anchor_rect = self.tooltip_rect(sink);
            sink.emit_action(ShellAction::ShowTooltip {
                owner: self.key.clone(),
                text: text.to_owned(),
                anchor_rect,
                monitor_name: self.transform.monitor_name.clone(),
                monitor_global_id: self.transform.monitor_global_id,
                is_panel: false,
            });
        } else {
            sink.emit_action(ShellAction::HideTooltip {
                owner: Some(self.key.clone()),
            });
        }
    }
}

impl BarRenderCtx<'_> {
    pub(super) fn anchor<S: StatusBarActionSink>(
        &self,
        node: El,
        key: &str,
        tooltip: Option<String>,
    ) -> El {
        let local = cached_rect(self.params.local_rects, key);
        let anchor = ControlAnchor {
            key: key.to_owned(),
            local: Arc::new(Mutex::new(local)),
            cache: self.params.local_rects.cloned(),
            registry: self.params.bar_anchors.cloned(),
            transform: self.transform.clone(),
        };
        let hover = tooltip.map(|text| (anchor.clone(), text));
        let node = node.on_layout(move |sink: &mut S, rect| anchor.on_layout(sink, rect));
        if let Some((anchor, text)) = hover {
            node.on_hover_change(move |sink: &mut S, hovered, _tx: &mut Tx| {
                anchor.on_hover(sink, hovered, &text);
            })
        } else {
            node
        }
    }
}
