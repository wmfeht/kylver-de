// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};
use std::time::Instant;

use kylver_kit::panel_ui::PanelStyle;
use kylver_luau::{ExtensionManager, PanelCtx};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    BarAnchorRegistry, ComponentHost, KeyboardMode, LUAU_PANEL_SURFACE_ID, LogicalRect,
    PanelBlurRect, PanelRole, PopoutKind, PopupCardSpec, PopupCoordinator, ShellAction,
    ShellComponent, ShellDispatcher, SurfaceContext, SurfaceLayer, SurfacePlacement, SurfaceSpec,
};
use rune::{Cx, El, Key, KeyEvent, Tx, el};

mod hud;
mod layout;
mod overflow_return;
pub use hud::LuauHudSurface;
use layout::PanelLayout;
#[cfg(test)]
use layout::compute_panel_vertical_bounds;
use overflow_return::{
    ReturnLink, mount_panel_card, pop_overflow_return, render_overflow_return_link,
};

use crate::bar::overflow::{
    BAR_OVERFLOW_OWNER_ID, BarOverflowRegistry, OverflowKeyCtx, OverflowPanelCtx,
    handle_overflow_panel_key, render_overflow_panel,
};
use crate::luau_renderer::{
    ExtensionActionSink, LuauActionSink, RenderViewCtx, ScaledImagePool, TooltipAnchorCache,
    default_image_cache, key_event_to_json, render_view_node,
};

pub const LUAU_OVERLAY_SLICES: &[ServiceSlice] = &ServiceSlice::ALL;

#[derive(Clone, Debug, PartialEq, Eq)]
struct PopoutKey {
    owner_id: String,
    content_panel_id: Option<String>,
}

impl PopoutKey {
    fn new(owner_id: String, content_panel_id: Option<String>) -> Self {
        Self {
            owner_id,
            content_panel_id,
        }
    }

    fn card_key(&self) -> String {
        match &self.content_panel_id {
            Some(content) => format!("{}:{content}", self.owner_id),
            None => self.owner_id.clone(),
        }
    }
}

pub struct LuauPanelSurface {
    extensions: Arc<Mutex<ExtensionManager>>,
    popups: Arc<Mutex<PopupCoordinator>>,
    bar_anchors: Arc<BarAnchorRegistry>,
    overflow: Option<BarOverflowRegistry>,
    tooltip_anchors: Arc<TooltipAnchorCache>,
    image_pool: Arc<ScaledImagePool>,
    dispatcher: ShellDispatcher,
    rendered_popout: Mutex<Option<PopoutKey>>,
}

impl std::fmt::Debug for LuauPanelSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LuauPanelSurface").finish_non_exhaustive()
    }
}

impl LuauPanelSurface {
    #[must_use]
    pub fn new(
        extensions: Arc<Mutex<ExtensionManager>>,
        popups: Arc<Mutex<PopupCoordinator>>,
        bar_anchors: Arc<BarAnchorRegistry>,
        dispatcher: ShellDispatcher,
    ) -> Self {
        Self {
            extensions,
            popups,
            bar_anchors,
            overflow: None,
            tooltip_anchors: Arc::new(TooltipAnchorCache::for_panel(dispatcher.clone())),
            image_pool: default_image_cache(),
            dispatcher,
            rendered_popout: Mutex::new(None),
        }
    }

    fn active_popout_key(&self) -> Option<PopoutKey> {
        let popups = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = popups.active()?;
        Some(PopoutKey::new(
            active.kind.owner_id().to_owned(),
            active.content_panel_id.clone(),
        ))
    }

    fn set_rendered_popout(&self, key: Option<PopoutKey>) {
        *self
            .rendered_popout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = key;
    }

    fn matching_rendered_popout(&self) -> Option<PopoutKey> {
        let active = self.active_popout_key()?;
        let rendered = self
            .rendered_popout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (rendered.as_ref() == Some(&active)).then_some(active)
    }

    #[must_use]
    pub fn with_overflow(mut self, overflow: BarOverflowRegistry) -> Self {
        self.overflow = Some(overflow);
        self
    }

    fn active_panel(&self, ctx: &SurfaceContext) -> Option<(String, Option<String>, PanelLayout)> {
        let mut popups = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = popups.refresh_luau_panel(ctx, &self.bar_anchors)?;
        let owner = active.kind.owner_id().to_owned();
        let content_panel_id = active.content_panel_id.clone();
        let (edge, clearance, _) = active.kind.bar_geometry();
        let rect = active.kind.card_rect();
        drop(popups);
        let layout = PanelLayout::new(ctx, rect, edge, clearance);
        let layout = if owner == BAR_OVERFLOW_OWNER_ID {
            layout.with_full_bleed(edge)
        } else {
            layout
        };
        Some((owner, content_panel_id, layout))
    }
}

impl LuauPanelSurface {
    fn pop_return_popout(&self, dispatcher: &ShellDispatcher) -> bool {
        pop_overflow_return(&self.extensions, &self.popups, dispatcher)
    }

    fn return_overflow_label(&self, inner_max_height: f32) -> Option<&'static str> {
        if inner_max_height < 340.0 {
            return None;
        }
        let popups = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (popups.return_popout_owner() == Some(BAR_OVERFLOW_OWNER_ID)).then_some("More Bar Items")
    }

    fn dispatch_panel_key(&self, key: &KeyEvent) -> Option<(String, (bool, Option<String>))> {
        let owner = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned)?;
        let handle = crate::luau_renderer::try_extension_handle(&self.extensions, &owner)
            .ok()
            .flatten()?;
        let res = handle
            .try_dispatch_key_with_reveal(key_event_to_json(key))
            .ok()?;
        Some((owner, res))
    }

    fn handle_fallback_key(&self, key: &KeyEvent, dispatcher: &ShellDispatcher) -> bool {
        if key.key == Key::Escape {
            if !self.pop_return_popout(dispatcher) {
                dispatcher.dispatch(ShellAction::DismissPopout);
            }
            return true;
        }
        key.key == Key::Left && self.pop_return_popout(dispatcher)
    }

    fn card_children(
        &self,
        (card_key, return_label): (&str, Option<&str>),
        (body, layout): (El, &PanelLayout),
        (look, panel_style): (&kylver_kit::look::KylverLook, PanelStyle),
    ) -> Vec<El> {
        let viewport = layout.viewport(card_key, body, look);
        match return_label {
            Some(label) => vec![
                render_overflow_return_link(
                    Arc::clone(&self.extensions),
                    Arc::clone(&self.popups),
                    self.dispatcher.clone(),
                    ReturnLink {
                        label,
                        look,
                        panel_style,
                    },
                ),
                viewport,
            ],
            None => vec![viewport],
        }
    }

    fn cycle_panel(&self, forward: bool) -> bool {
        let mut popups = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = popups.cycle_same_section_panel(forward).cloned();
        if let (Some(target), Some(active)) = (&next, popups.active()) {
            let (bar_edge, bar_thickness, monitor_size) = active.kind.bar_geometry();
            let spec = PopupCardSpec {
                panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
                owner_id: target.owner_id.clone(),
                section: target.section,
                anchor_rect: target.rect,
                size: (360.0, 420.0),
                max_height: None,
                bar_edge,
                bar_thickness,
                gaps_out: 8.0,
                monitor_size,
                monitor_global_id: target.monitor_global_id,
                outside_click_dismiss: true,
            };
            let _ = popups.request_popout(PopoutKind::Card(spec), false, Instant::now());
        }
        next.is_some()
    }

    fn empty_panel(&self, ctx: &SurfaceContext) -> El {
        self.set_rendered_popout(None);
        if ctx.visible {
            self.dispatcher.dispatch(ShellAction::DismissPopout);
        }
        el().key("luau-panel-empty")
            .w_full()
            .h_full()
            .on_press(|host: &mut ComponentHost| {
                host.dispatch(ShellAction::DismissPopout);
            })
    }

    fn panel_node(&self, owner_id: &str, panel_ctx: &PanelCtx) -> Option<kylver_luau::ViewNode> {
        let handle = match crate::luau_renderer::try_extension_handle(&self.extensions, owner_id) {
            Ok(handle) => handle?,
            Err(()) => {
                return Some(kylver_luau::ViewNode::stale_badge(
                    owner_id,
                    "extension manager busy",
                ));
            }
        };
        let disp = self.dispatcher.clone();
        handle.render_panel_with_timeout(
            panel_ctx,
            kylver_luau::DEFAULT_BAR_RENDER_WAIT,
            move || {
                disp.dispatch(ShellAction::RequestRedraw);
            },
        )
    }

    fn render_body(
        &self,
        ctx: &SurfaceContext,
        look: &kylver_kit::look::KylverLook,
        panel: (&str, Option<String>, &PanelLayout),
    ) -> Option<El> {
        let (owner_id, content_panel_id, layout) = panel;
        let panel_style = PanelStyle::from_look(look);
        let monitor_name = ctx.output_name().unwrap_or("primary").to_owned();
        let monitor_gid = ctx.output.as_ref().map(|o| o.global_name);
        if owner_id == BAR_OVERFLOW_OWNER_ID {
            let (items, focused_index) = self
                .overflow
                .as_ref()
                .map(|reg| {
                    (
                        reg.items(&monitor_name),
                        reg.menu_state(&monitor_name).focused_index,
                    )
                })
                .unwrap_or_default();
            return Some(render_overflow_panel::<ComponentHost>(OverflowPanelCtx {
                items: &items,
                focused_index,
                monitor_name,
                monitor_gid,
                output_size: layout.output_size,
                bar_edge: ctx.snapshot.config.bar.position,
                bar_thickness: layout.bar_thickness,
                width: layout.inner_content_width,
                look,
                extensions: Arc::clone(&self.extensions),
                popups: Arc::clone(&self.popups),
                anchors: Arc::clone(&self.bar_anchors),
                dispatcher: self.dispatcher.clone(),
            }));
        }
        let panel_ctx = PanelCtx {
            monitor_name: monitor_name.clone(),
            panel_id: Some(content_panel_id.unwrap_or_else(|| owner_id.to_owned())),
            width: layout.inner_content_width,
            max_height: layout.inner_max_height,
            font_scale: panel_style.font_scale,
            reduce_motion: !look.animations,
        };
        let view_node = self.panel_node(owner_id, &panel_ctx)?;
        let action_sink: Arc<dyn LuauActionSink> = Arc::new(ExtensionActionSink::new(
            Arc::clone(&self.extensions),
            self.dispatcher.clone(),
        ));
        let render_ctx = RenderViewCtx::panel(look, owner_id.to_owned(), action_sink)
            .with_image_pool(Arc::clone(&self.image_pool))
            .with_panel_style(panel_style)
            .with_monitor(Some(monitor_name), monitor_gid)
            .with_panel_surface(true, (0.0, 0.0), layout.output_size)
            .with_tooltip_anchors(Arc::clone(&self.tooltip_anchors))
            .with_scroll_gutter(crate::luau_scroll::PANEL_SCROLL_GUTTER_PX);
        Some(render_view_node(&view_node, &render_ctx))
    }
    fn handle_overflow_key(
        &self,
        ctx: &SurfaceContext,
        key: &KeyEvent,
        (tx, dispatcher): (&mut Tx, &ShellDispatcher),
    ) -> bool {
        handle_overflow_panel_key(
            key,
            OverflowKeyCtx {
                monitor_name: ctx.output_name().unwrap_or("primary").to_owned(),
                monitor_gid: ctx.output.as_ref().map(|o| o.global_name),
                output_size: ctx.output_size(),
                bar_edge: ctx.snapshot.config.bar.position,
                registry: self.overflow.as_ref(),
                tx: Some(tx),
                extensions: Arc::clone(&self.extensions),
                popups: Arc::clone(&self.popups),
                anchors: Arc::clone(&self.bar_anchors),
                dispatcher: dispatcher.clone(),
            },
        )
    }
}

impl ShellComponent for LuauPanelSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            role: PanelRole::Panel,
            layer: SurfaceLayer::Top,
            placement: SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::OnDemand,
            initially_visible: false,
            glass_blur_px: 16,
            glass_opacity_u8: 238,
        }
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        LUAU_OVERLAY_SLICES
    }

    fn glass_spec(&self, ctx: &SurfaceContext) -> PanelGlassSpec {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        crate::panel_glass_spec_from_look(&look)
    }

    fn font_families(&self, ctx: &SurfaceContext) -> Option<(String, String)> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        Some(crate::shell_font_families_for_look(&look, None))
    }

    fn on_show(&mut self) {
        self.set_rendered_popout(None);
    }

    fn on_hide(&mut self) {
        self.set_rendered_popout(None);
        self.image_pool.clear();
        self.tooltip_anchors.clear();
    }

    fn on_context(&mut self, _ctx: &SurfaceContext) {
        let active = self.active_popout_key();
        let changed = {
            let mut rendered = self
                .rendered_popout
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if rendered.as_ref() != active.as_ref() {
                *rendered = None;
                true
            } else {
                false
            }
        };
        if changed {
            self.image_pool.clear();
            self.tooltip_anchors.clear();
        }
    }

    fn on_key(
        &mut self,
        ctx: &SurfaceContext,
        key: &KeyEvent,
        tx: &mut Tx,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        let owner = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned);
        if owner.as_deref() == Some(BAR_OVERFLOW_OWNER_ID) {
            return self.handle_overflow_key(ctx, key, (tx, dispatcher));
        }
        if key.key == Key::Tab && self.cycle_panel(!key.mods.shift) {
            dispatcher.dispatch(ShellAction::RequestRedraw);
            return true;
        }
        if key.key == Key::Tab {
            return false;
        }
        let dispatch = self.dispatch_panel_key(key);
        if let Some((ext_id, (true, reveal))) = dispatch {
            finish_handled_key((&ext_id, reveal), tx, dispatcher);
            return true;
        }
        if self.handle_fallback_key(key, dispatcher) {
            return true;
        }
        if dispatch.is_some() {
            dispatcher.dispatch(ShellAction::RequestRedraw);
            return true;
        }
        false
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        let Some((owner_id, content_panel_id, mut layout)) = self.active_panel(ctx) else {
            return self.empty_panel(ctx);
        };
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let panel_style = PanelStyle::from_look(&look);
        let return_label = self.return_overflow_label(layout.inner_max_height);
        if return_label.is_some() {
            layout.inner_max_height =
                (layout.inner_max_height - (28.0 * panel_style.font_scale + 6.0)).max(0.0);
        }
        let Some(body) =
            self.render_body(ctx, &look, (&owner_id, content_panel_id.clone(), &layout))
        else {
            return self.empty_panel(ctx);
        };
        let popout_key = PopoutKey::new(owner_id.clone(), content_panel_id);
        let card_key = popout_key.card_key();
        self.set_rendered_popout(Some(popout_key));
        let card_children = self.card_children(
            (&card_key, return_label),
            (body, &layout),
            (&look, panel_style),
        );
        mount_panel_card(
            (&card_key, &owner_id),
            &layout,
            (&look, panel_style),
            card_children,
        )
    }

    fn has_custom_input_region(&self) -> bool {
        true
    }

    fn input_region(
        &self,
        ctx: &SurfaceContext,
        elements: &[rune::ElementInfo],
    ) -> Option<Vec<LogicalRect>> {
        if !ctx.visible || self.matching_rendered_popout().is_none() {
            return Some(Vec::new());
        }
        let has_rendered_backdrop = elements
            .iter()
            .any(|el| el.key.as_deref() == Some("luau-panel-backdrop"));
        if has_rendered_backdrop {
            // Full-surface input region so clicks on the popup card work and clicks outside hit
            // `luau-panel-backdrop` to dismiss the popup.
            None
        } else {
            // Empty click-through input region whenever no interactive popup + backdrop is mounted.
            Some(Vec::new())
        }
    }

    fn has_custom_blur_rect(&self) -> bool {
        true
    }

    fn blur_rect(
        &self,
        ctx: &SurfaceContext,
        elements: &[rune::ElementInfo],
    ) -> Option<PanelBlurRect> {
        if !ctx.visible {
            return None;
        }
        let active = self.matching_rendered_popout()?;
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let style = PanelStyle::from_look(&look);
        let radius = look.panel_corner_radius(style.corner_radius);
        let card_key = format!("luau-panel-card:{}", active.card_key());
        crate::blur_rect_from_element(elements, |key| key == card_key, radius)
    }
}

impl Drop for LuauPanelSurface {
    fn drop(&mut self) {
        self.image_pool.clear();
    }
}

fn finish_handled_key(
    (ext_id, reveal): (&str, Option<String>),
    tx: &mut Tx,
    dispatcher: &ShellDispatcher,
) {
    if let Some(target) = reveal {
        tx.scroll_into_view(format!("luau:{ext_id}:{target}"));
    }
    dispatcher.dispatch(ShellAction::RequestRedraw);
}

#[cfg(test)]
use kylver_shell_core::LUAU_HUD_SURFACE_ID;
#[cfg(test)]
mod appearance_tests;
#[cfg(test)]
mod geometry_tests;
#[cfg(test)]
mod tests;
