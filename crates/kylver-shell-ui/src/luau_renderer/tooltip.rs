// SPDX-License-Identifier: MIT

use kylver_luau::ActionBinding;
use kylver_shell_core::{
    BarEdge, LogicalRect, ShellAction, ShellDispatcher, translate_bar_rect_to_monitor_with_bleed,
};
use rune::{El, Tx};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::{LuauHostTarget, RenderViewCtx, finite_or, merge_event_payload};

pub const DEFAULT_TOOLTIP_ANCHOR_CAPACITY: usize = 512;

#[derive(Debug)]
struct TooltipAnchorCacheInner {
    capacity: usize,
    tick: u64,
    entries: HashMap<String, (LogicalRect, u64)>,
    // The bar has one pointer. Retain only its surface-qualified key and last published text.
    hovered: Option<ActiveHover>,
}

#[derive(Debug)]
struct ActiveHover {
    key: String,
    owner: String,
    text: String,
    updates: ShellDispatcher,
}

#[derive(Debug)]
pub struct TooltipAnchorCache {
    inner: Mutex<TooltipAnchorCacheInner>,
    dispatcher: Option<ShellDispatcher>,
    sync_text_updates: bool,
}

impl Default for TooltipAnchorCache {
    fn default() -> Self {
        Self::new(DEFAULT_TOOLTIP_ANCHOR_CAPACITY)
    }
}

impl TooltipAnchorCache {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(TooltipAnchorCacheInner {
                capacity: capacity.max(1),
                tick: 0,
                entries: HashMap::new(),
                hovered: None,
            }),
            dispatcher: None,
            sync_text_updates: false,
        }
    }

    pub(crate) fn for_bar(dispatcher: ShellDispatcher) -> Self {
        Self {
            dispatcher: Some(dispatcher),
            sync_text_updates: true,
            ..Self::default()
        }
    }

    pub(crate) fn for_panel(dispatcher: ShellDispatcher) -> Self {
        Self {
            dispatcher: Some(dispatcher),
            sync_text_updates: false,
            ..Self::default()
        }
    }

    fn has_hover(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .hovered
            .is_some()
    }

    fn record_hover(
        &self,
        host: &mut impl LuauHostTarget,
        target: (&str, &str),
        tip: Option<&str>,
    ) {
        let (key, owner) = target;
        let Some(dispatcher) = &self.dispatcher else {
            return;
        };
        let entered = tip.map(|text| ActiveHover {
            key: key.to_owned(),
            owner: owner.to_owned(),
            text: text.to_owned(),
            updates: host.bar_tooltip_updates(dispatcher.clone()),
        });
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entered) = entered {
            inner.hovered = Some(entered);
        } else if inner.hovered.as_ref().is_some_and(|hover| hover.key == key) {
            inner.hovered = None;
        }
    }

    fn clear_hovered_key(&self, key: &str) {
        let expired = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if inner.hovered.as_ref().is_some_and(|hover| hover.key == key) {
                inner.hovered.take()
            } else {
                None
            }
        };
        if let Some(hover) = expired {
            hover.updates.dispatch(ShellAction::HideTooltip {
                owner: Some(hover.owner),
            });
        }
    }

    #[must_use]
    pub fn get_and_touch(&self, key: &str) -> Option<LogicalRect> {
        self.lookup(key, None).0
    }

    // Compare text while holding the existing anchor lock; no per-frame update queue.
    fn lookup(
        &self,
        key: &str,
        tip: Option<&str>,
    ) -> (Option<LogicalRect>, Option<ShellDispatcher>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.tick = inner.tick.wrapping_add(1);
        let stamp = inner.tick;
        let rect = inner.entries.get_mut(key).map(|entry| {
            entry.1 = stamp;
            entry.0
        });
        let (Some(hover), Some(text)) = (&mut inner.hovered, tip) else {
            return (rect, None);
        };
        if !self.sync_text_updates {
            return (rect, None);
        }
        if hover.key != key || hover.text == text {
            return (rect, None);
        }
        text.clone_into(&mut hover.text);
        (rect, Some(hover.updates.clone()))
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<LogicalRect> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .get(key)
            .map(|(rect, _)| *rect)
    }

    pub fn insert(&self, key: String, rect: LogicalRect) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.tick = inner.tick.wrapping_add(1);
        let stamp = inner.tick;
        if let Some(existing) = inner.entries.get_mut(&key) {
            *existing = (rect, stamp);
            return;
        }
        if inner.entries.len() >= inner.capacity
            && let Some(oldest_key) = inner
                .entries
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
        {
            let _ = inner.entries.remove(&oldest_key);
        }
        inner.entries.insert(key, (rect, stamp));
    }

    pub fn clear(&self) {
        let expired = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.entries.clear();
            inner.hovered.take()
        };
        if let Some(hover) = expired {
            hover.updates.dispatch(ShellAction::HideTooltip {
                owner: Some(hover.owner),
            });
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Clone, Debug)]
struct WidgetAnchorTransform {
    bar_edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    output_size: (f32, f32),
    bleed_px: f32,
    translate_bar: bool,
    is_panel: bool,
    panel_origin: (f32, f32),
    monitor_name: Option<String>,
    monitor_global_id: Option<u32>,
}

fn sanitize_local_rect(rect: [f32; 4]) -> Option<LogicalRect> {
    if !rect.iter().all(|v| v.is_finite()) {
        return None;
    }
    if rect[2] <= 0.0 || rect[3] <= 0.0 {
        return None;
    }
    Some(LogicalRect::from_array(rect))
}

impl WidgetAnchorTransform {
    fn translate_local_logical_rect(&self, local: LogicalRect) -> LogicalRect {
        if self.translate_bar {
            translate_bar_rect_to_monitor_with_bleed(
                local,
                self.bar_edge,
                self.bar_thickness,
                self.floating_margins,
                self.output_size,
                self.bleed_px,
            )
        } else {
            let ox = finite_or(self.panel_origin.0, 0.0);
            let oy = finite_or(self.panel_origin.1, 0.0);
            LogicalRect {
                x: local.x + ox,
                y: local.y + oy,
                width: local.width,
                height: local.height,
            }
        }
    }

    fn cache_key(&self, owner_key: &str) -> String {
        let mon = self.monitor_name.as_deref().unwrap_or("primary");
        let gid = self.monitor_global_id.unwrap_or(0);
        format!("{mon}:{gid}:{}:{owner_key}", self.is_panel)
    }
}

fn fallback_tooltip_anchors() -> Arc<TooltipAnchorCache> {
    static CACHE: std::sync::OnceLock<Arc<TooltipAnchorCache>> = std::sync::OnceLock::new();
    Arc::clone(CACHE.get_or_init(|| Arc::new(TooltipAnchorCache::default())))
}

impl RenderViewCtx<'_> {
    fn anchor_transform(&self) -> WidgetAnchorTransform {
        WidgetAnchorTransform {
            bar_edge: self.bar_edge,
            bar_thickness: self.bar_thickness,
            floating_margins: self.floating_margins,
            output_size: self.output_size,
            bleed_px: self.bleed_px,
            translate_bar: self.is_bar && !self.is_panel && !self.output_local_layout,
            is_panel: self.is_panel,
            panel_origin: self.panel_origin,
            monitor_name: self.monitor_name.clone(),
            monitor_global_id: self.monitor_global_id,
        }
    }
}

struct TooltipAnchor {
    transform: WidgetAnchorTransform,
    cache_key: String,
    cache: Arc<TooltipAnchorCache>,
    cell: Arc<Mutex<Option<LogicalRect>>>,
}

impl TooltipAnchor {
    fn attach<S: LuauHostTarget>(
        mut node_el: El,
        ctx: &RenderViewCtx<'_>,
        owner_key: &str,
        tip: &str,
    ) -> (El, Self) {
        let transform = ctx.anchor_transform();
        let cache_key = transform.cache_key(owner_key);
        let cache = ctx
            .tooltip_anchors
            .clone()
            .unwrap_or_else(fallback_tooltip_anchors);

        let (initial_local, updates) = cache.lookup(&cache_key, Some(tip));
        if let Some(dispatcher) = updates {
            dispatcher.dispatch(ShellAction::SyncBarTooltip {
                owner: owner_key.to_owned(),
                text: tip.to_owned(),
                monitor_global_id: ctx.monitor_global_id,
            });
        }
        let cell = Arc::new(Mutex::new(initial_local));
        let cell_for_layout = Arc::clone(&cell);
        let cache_for_layout = Arc::clone(&cache);
        let cache_key_for_layout = cache_key.clone();
        node_el = node_el.on_layout_tx(move |_s: &mut S, rect: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            if let Some(local) = sanitize_local_rect(rect) {
                *cell_for_layout
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(local);
                cache_for_layout.insert(cache_key_for_layout.clone(), local);
            }
        });

        (
            node_el,
            Self {
                transform,
                cache_key,
                cache,
                cell,
            },
        )
    }

    fn action(&self, owner: &str, tip: &str, hovered: bool) -> ShellAction {
        if !hovered {
            return ShellAction::HideTooltip {
                owner: Some(owner.to_owned()),
            };
        }
        let local_rect = *self
            .cell
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let anchor_rect = local_rect
            .or_else(|| self.cache.get(&self.cache_key))
            .map(|local| self.transform.translate_local_logical_rect(local));
        ShellAction::ShowTooltip {
            owner: owner.to_owned(),
            text: tip.to_owned(),
            anchor_rect,
            monitor_name: self.transform.monitor_name.clone(),
            monitor_global_id: self.transform.monitor_global_id,
            is_panel: self.transform.is_panel,
        }
    }
}

fn clear_lost_tooltip(ctx: &RenderViewCtx<'_>, node_owner_key: &str) {
    let Some(cache) = &ctx.tooltip_anchors else {
        return;
    };
    if !cache.has_hover() {
        return;
    }
    let cache_key = ctx.anchor_transform().cache_key(node_owner_key);
    cache.clear_hovered_key(&cache_key);
}

pub(super) fn attach_hover_and_tooltip<S: LuauHostTarget>(
    node_el: El,
    events: &ActionBinding,
    ctx: &RenderViewCtx<'_>,
    node_owner_key: &str,
) -> El {
    let tooltip = events
        .tooltip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let hover_action = events.on_hover_change.clone();

    if tooltip.is_none() {
        clear_lost_tooltip(ctx, node_owner_key);
    }

    if tooltip.is_none() && hover_action.is_none() {
        return node_el;
    }

    let (node_el, tooltip) = if let Some(tip) = tooltip {
        let (node_el, anchor) = TooltipAnchor::attach::<S>(node_el, ctx, node_owner_key, &tip);
        (node_el, Some((tip, anchor)))
    } else {
        (node_el, None)
    };

    let owner_key = node_owner_key.to_owned();

    let sink = hover_action.as_ref().map(|_| Arc::clone(&ctx.action_sink));
    let ext_id = ctx.ext_id.clone();

    node_el.on_hover_change(move |s: &mut S, hovered: bool, tx: &mut Tx| {
        if hover_action.is_none() {
            tx.live_only();
        }
        if let Some((tip, anchor)) = &tooltip {
            anchor
                .cache
                .record_hover(s, (&anchor.cache_key, &owner_key), hovered.then_some(tip));
            s.emit_shell_action(anchor.action(&owner_key, tip, hovered));
        }

        if let (Some(action), Some(action_sink)) = (&hover_action, &sink) {
            let payload =
                merge_event_payload(action.payload.as_ref(), json!({ "hovered": hovered }));
            action_sink.dispatch_action(&ext_id, &action.handler, payload);
        }
    })
}
