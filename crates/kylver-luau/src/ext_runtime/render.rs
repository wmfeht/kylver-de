// SPDX-License-Identifier: MIT

use super::*;

enum Surface {
    Panel,
    Hud,
    Modal,
}

impl ExtensionManager {
    /// Lazily renders an extension's panel body (`PopupCard` or `KeyboardPanel`).
    pub fn render_panel(&mut self, ext_id: &str, panel_ctx: &PanelCtx) -> Option<ViewNode> {
        self.render_surface(ext_id, Surface::Panel, panel_ctx)
    }

    /// Renders an extension's fullscreen HUD overlay (`render_hud` or legacy `render_overlay`).
    pub fn render_hud(&mut self, ext_id: &str, overlay_ctx: &OverlayCtx) -> Option<ViewNode> {
        self.render_surface(ext_id, Surface::Hud, overlay_ctx)
    }

    /// Alias for [`Self::render_hud`].
    pub fn render_overlay(&mut self, ext_id: &str, overlay_ctx: &OverlayCtx) -> Option<ViewNode> {
        self.render_hud(ext_id, overlay_ctx)
    }

    /// Renders a standalone modal extension's declarative [`ViewNode`] tree via `render_modal`.
    pub fn render_modal(&mut self, ext_id: &str, ctx: &ModalCtx) -> Option<ViewNode> {
        self.render_surface(ext_id, Surface::Modal, ctx)
    }

    fn render_surface<C: Serialize>(
        &mut self,
        ext_id: &str,
        surface: Surface,
        ctx: &C,
    ) -> Option<ViewNode> {
        let budget = self.interrupt_budget;
        let ext = self.extensions.get_mut(ext_id)?;

        if matches!(surface, Surface::Modal) && !ext.manifest.has_kind(ExtensionKind::Modal) {
            return None;
        }
        match &ext.status {
            ExtensionStatus::Disabled => return None,
            ExtensionStatus::Error { message, .. } => {
                return Some(ViewNode::error_badge(ext_id, message));
            }
            ExtensionStatus::Active => {}
        }

        let hooks: &[&str] = match surface {
            Surface::Panel => &["render_panel"],
            Surface::Hud => &["render_hud", "render_overlay"],
            Surface::Modal => &["render_modal"],
        };
        let started = Instant::now();
        let result = invoke_render(ext, hooks, ctx, budget);
        let elapsed_us = started.elapsed().as_micros() as u64;

        match result {
            Ok(node) => {
                match surface {
                    Surface::Panel => ext.diagnostics.panel_renders += 1,
                    Surface::Hud => ext.diagnostics.hud_renders += 1,
                    Surface::Modal => ext.diagnostics.modal_renders += 1,
                }
                ext.diagnostics.last_render_us = elapsed_us;
                node
            }
            Err((message, traceback)) => {
                record_extension_error(ext, &message, &traceback);
                Some(ViewNode::error_badge(ext_id, &message))
            }
        }
    }
}

fn invoke_render<C: Serialize>(
    ext: &ExtensionInstance,
    hooks: &[&str],
    ctx: &C,
    budget: Duration,
) -> Result<Option<ViewNode>, (String, String)> {
    let Some(lua) = ext.lua.as_ref() else {
        return Ok(None);
    };

    let module: Table = lua
        .named_registry_value(MODULE_KEY)
        .map_err(|e| drop_timeout(split_lua_error(&e, false)))?;
    let state: Value = lua
        .named_registry_value(STATE_KEY)
        .map_err(|e| drop_timeout(split_lua_error(&e, false)))?;

    let mut render_fn: Option<Function> = None;
    for hook in hooks {
        if let Some(func) = module
            .get::<Option<Function>>(*hook)
            .map_err(|e| drop_timeout(split_lua_error(&e, false)))?
        {
            render_fn = Some(func);
            break;
        }
    }
    let Some(render_fn) = render_fn else {
        return Ok(None);
    };

    let lua_ctx = to_lua_value(lua, ctx).map_err(|e| drop_timeout(split_lua_error(&e, false)))?;

    let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget);
    let ret: Value = render_fn
        .call::<Value>((state, lua_ctx))
        .map_err(|e| drop_timeout(split_lua_error(&e, guard.was_timed_out())))?;
    guard.check_timeout().map_err(drop_timeout)?;

    let lowered =
        ViewNode::from_lua_optional(lua, ret).map_err(|err| (err.to_string(), String::new()))?;
    guard.check_timeout().map_err(drop_timeout)?;
    Ok(lowered)
}

impl ExtensionManager {
    /// Renders an extension's bar [`ViewNode`] for `monitor_ctx`, using its cached node when clean.
    pub fn render_bar(&mut self, ext_id: &str, monitor_ctx: &MonitorCtx) -> Option<ViewNode> {
        let budget = self.interrupt_budget;
        let ext = self.extensions.get_mut(ext_id)?;

        match &ext.status {
            ExtensionStatus::Disabled => return None,
            ExtensionStatus::Error { message, .. } => {
                return Some(ViewNode::error_badge(ext_id, message));
            }
            ExtensionStatus::Active => {}
        }

        let panel_open_changed = ext.last_panel_open.get(&monitor_ctx.monitor_name).copied()
            != Some(monitor_ctx.panel_open);
        if panel_open_changed {
            ext.bar_cache.remove(&monitor_ctx.monitor_name);
        }

        if let Some(cached) = ext.cached_bar(monitor_ctx, panel_open_changed) {
            return cached.node.clone();
        }

        let started = Instant::now();
        let result = invoke_render(ext, &["render_bar"], monitor_ctx, budget);
        let elapsed_us = started.elapsed().as_micros() as u64;

        match result {
            Ok(node) => {
                ext.diagnostics.bar_renders += 1;
                ext.diagnostics.last_render_us = elapsed_us;
                ext.last_panel_open
                    .insert(monitor_ctx.monitor_name.clone(), monitor_ctx.panel_open);
                ext.bar_cache.insert(
                    monitor_ctx.monitor_name.clone(),
                    CachedBarRender {
                        ctx: monitor_ctx.clone(),
                        node: node.clone(),
                    },
                );
                ext.dirty = false;
                node
            }
            Err((message, traceback)) => {
                record_extension_error(ext, &message, &traceback);
                Some(ViewNode::error_badge(ext_id, &message))
            }
        }
    }
}

impl ExtensionInstance {
    fn cached_bar(
        &mut self,
        ctx: &MonitorCtx,
        panel_open_changed: bool,
    ) -> Option<&CachedBarRender> {
        if self.dirty || panel_open_changed {
            return None;
        }
        let cached = self
            .bar_cache
            .get(&ctx.monitor_name)
            .filter(|cached| &cached.ctx == ctx)?;
        self.diagnostics.bar_cache_hits += 1;
        Some(cached)
    }
}
